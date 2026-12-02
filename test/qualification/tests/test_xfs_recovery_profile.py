# SPDX-License-Identifier: MPL-2.0

import base64
import hashlib
import lzma
from pathlib import Path
import unittest

from fixtures import xfs_dirty
from qualcore.runner import load_selection


class XfsRecoveryProfileTests(unittest.TestCase):
    def test_attribute_split_is_a_paired_repair_validated_case(self):
        repo = Path(__file__).resolve().parents[3]
        selection = load_selection(repo, "xfs-recovery")
        self.assertEqual(selection.case_ids, ("xfs.recover-marker", "xfs.recover-attributes"))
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
        log = lzma.decompress((xfs_dirty.HERE / "linux-attr-writes.log.xz").read_bytes())
        self.assertEqual(hashlib.sha256(log).hexdigest(), xfs_dirty.ATTR_LOG_SHA256)


if __name__ == "__main__":
    unittest.main()
