# SPDX-License-Identifier: MPL-2.0

import base64
import hashlib
import lzma
from pathlib import Path
import unittest

from fixtures import xfs_dirty
from fixtures.sector_delta import parse_xfdelta
from qualcore.runner import load_selection


class XfsRecoveryProfileTests(unittest.TestCase):
    def test_attribute_split_is_a_paired_repair_validated_case(self):
        repo = Path(__file__).resolve().parents[3]
        selection = load_selection(repo, "xfs-recovery")
        self.assertEqual(selection.case_ids, (
            "xfs.recover-marker",
            "xfs.recover-attributes",
            "xfs.recover-rmap-unmaps",
            "xfs.recover-rui-first-home-sector",
        ))
        for case in selection.cases:
            self.assertIn("xfsprogs-repair", case.validators)
        case = selection.case_map["xfs.recover-attributes"]
        self.assertEqual(case.payload["disk_image"], "xfs-attr-cut.xfs")
        self.assertTrue(case.payload["expect_writes"])
        subtests = {subtest.subtest_id: subtest for subtest in case.expected_subtests}
        self.assertEqual(subtests["attribute-count"].assertions[0].expected, 48)
        self.assertEqual(subtests["attribute-values"].assertions[0].expected, 48)
        for index in (0, 7, 16, 25, 47):
            expected = bytes([index] + [ord("a") + position % 26 for position in range(1, 192)])
            encoded = subtests[f"attribute-{index:03}"].assertions[0].expected
            self.assertEqual(base64.b64decode(encoded, validate=True), expected)
        rmap = selection.case_map["xfs.recover-rmap-unmaps"]
        self.assertEqual(rmap.payload["disk_image"], "xfs-efi-cut.xfs")
        self.assertTrue(rmap.payload["adapter_nvme_atomic"])
        self.assertTrue(rmap.payload["expect_writes"])
        rui = selection.case_map["xfs.recover-rui-first-home-sector"]
        self.assertEqual(rui.payload["disk_image"], "xfs-rui-home-cut.xfs")
        self.assertTrue(rui.payload["adapter_nvme_atomic"])
        self.assertTrue(rui.payload["expect_writes"])
        self.assertIn("reference-contract", rui.validators)
        self.assertIn("xfsprogs-repair", rui.validators)
        self.assertEqual(
            tuple(subtest.subtest_id for subtest in rui.expected_subtests),
            tuple(subtest.subtest_id for subtest in rmap.expected_subtests),
        )
        refusal = load_selection(repo, "xfs-recovery-refusal").case_map["xfs.refuse-rmap-nonatomic"]
        self.assertEqual(refusal.payload["disk_image"], rmap.payload["disk_image"])
        self.assertFalse(refusal.payload["adapter_nvme_atomic"])
        self.assertFalse(refusal.payload["expect_writes"])
        log = lzma.decompress((xfs_dirty.HERE / "linux-attr-writes.log.xz").read_bytes())
        self.assertEqual(hashlib.sha256(log).hexdigest(), xfs_dirty.ATTR_LOG_SHA256)

    def test_rui_home_cut_has_a_pinned_sector_delta(self):
        delta = lzma.decompress((xfs_dirty.HERE / "rui-home-cut.delta.xz").read_bytes())
        self.assertEqual(hashlib.sha256(delta).hexdigest(), xfs_dirty.RUI_HOME_CUT_DELTA_SHA256)
        sectors = [sector for sector, _ in parse_xfdelta(delta, xfs_dirty.xfs.SIZE)]
        self.assertEqual(sectors, [41, *range(329287, 329297)])
        self.assertEqual(xfs_dirty.RUI_HOME_CUT_IMAGE_SHA256, "64efd0dce5f104e418ff6c91072044a6b1087dfbe075f40c2ac26de09cedea2c")


if __name__ == "__main__":
    unittest.main()
