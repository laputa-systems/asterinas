# SPDX-License-Identifier: MPL-2.0
import base64
import unittest

from qualcore.ext4_suites import read_suite_reports


def report(name: str, data: str) -> str:
    encoded = base64.b64encode(data.encode()).decode()
    return f"EXT4_REPORT_BEGIN {name}\n{encoded}\nEXT4_REPORT_END\n"


class NativeReportsTest(unittest.TestCase):
    def test_native_tap_requires_each_selected_assertion(self):
        selection = {"mkdir/00.t": 2}
        passing = report("mkdir/00.t", "1..2\nok 1\nok 2\n")
        self.assertEqual(read_suite_reports(passing, "pjdfstest", selection)[1], [])
        for stream in (passing + passing, passing[:-8],
                       report("mkdir/00.t", "1..1\nok 1\n"),
                       report("mkdir/00.t", "1..2\nok 1\nnot ok 2 # TODO\n"),
                       report("mkdir/00.t", "1..2\nok 1\nok 2 # SKIP\n")):
            with self.subTest(stream=stream):
                self.assertTrue(read_suite_reports(stream, "pjdfstest", selection)[1])

    def test_xfstests_requires_complete_unskipped_xunit(self):
        selection = {"generic/002": 1}
        header = '<testsuite name="xfstests" time="1" tests="1" failures="0" skipped="{}">'
        case = '<testcase name="generic/002">{}</testcase></testsuite>'
        passing = report("xunit", header.format(0) + case.format(""))
        self.assertEqual(read_suite_reports(passing, "xfstests", selection)[1], [])
        skipped = report("xunit", header.format(1) + case.format("<skipped/>"))
        self.assertTrue(read_suite_reports(skipped, "xfstests", selection)[1])
