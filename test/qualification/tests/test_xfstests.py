import unittest

from qualcore.xfstests import parse_xfstests_report


def report(cases: str, tests: int = 2, failures: int = 0, skipped: int = 0, time: str = "3") -> bytes:
    return (f'<testsuite name="xfstests" tests="{tests}" failures="{failures}" '
            f'skipped="{skipped}" time="{time}">{cases}</testsuite>').encode()


class XfstestsReportTest(unittest.TestCase):
    def test_native_terminal_outcomes(self):
        data = report('<testcase classname="xfstests.global" name="generic/001" time="1"/>'
                      '<testcase classname="xfstests.global" name="generic/002" time="2">'
                      '<failure message="bad" type="TestFail"/></testcase>', failures=1)
        result = parse_xfstests_report(data, {"generic/001", "generic/002"})
        self.assertEqual(result.cases, {"generic/001": "passed", "generic/002": "failed"})
        self.assertEqual((result.tests, result.failures, result.skipped), (2, 1, 0))
        self.assertEqual(result.diagnostics, [])

    def test_missing_and_unexpected_selected_cases(self):
        data = report('<testcase name="generic/001"/><testcase name="generic/003"/>')
        result = parse_xfstests_report(data, {"generic/001", "generic/002"})
        self.assertIn("missing-xfstests: generic/002", result.diagnostics)
        self.assertIn("unexpected-xfstests: generic/003", result.diagnostics)

    def test_skips_are_not_passes(self):
        data = report('<testcase name="generic/001"><skipped message="no feature"/></testcase>'
                      '<testcase name="generic/002"><skipped/></testcase>', skipped=2)
        result = parse_xfstests_report(data, {"generic/001", "generic/002"})
        self.assertEqual(result.skipped, 2)
        self.assertEqual(result.cases["generic/001"], "skipped")
        self.assertIn("all-xfstests-skipped", result.diagnostics)
        mixed = report('<testcase name="generic/001"><skipped/></testcase>'
                       '<testcase name="generic/002"/>', skipped=1)
        mixed_result = parse_xfstests_report(mixed, {"generic/001", "generic/002"})
        self.assertEqual(mixed_result.cases["generic/001"], "skipped")
        self.assertEqual(mixed_result.diagnostics, [])

    def test_empty_missing_duplicate_and_incomplete(self):
        self.assertTrue(parse_xfstests_report(b"", {"generic/001"}).diagnostics)
        empty = parse_xfstests_report(report('', tests=0), set())
        self.assertIn("zero-matching-xfstests", empty.diagnostics)
        self.assertIn("missing-xfstests-report", parse_xfstests_report(None, {"generic/001"}).diagnostics)
        duplicate = report('<testcase name="generic/001"/><testcase name="generic/001"/>')
        self.assertTrue(parse_xfstests_report(duplicate, {"generic/001"}).diagnostics)
        partial = report('<testcase name="generic/001"/>', tests=1, time="")
        self.assertTrue(parse_xfstests_report(partial, {"generic/001"}).diagnostics)

    def test_missing_file_reported_as_pass_is_detected_by_count(self):
        data = report('<testcase name="generic/001"/>', tests=0)
        self.assertTrue(parse_xfstests_report(data, {"generic/001"}).diagnostics)

    def test_malformed_and_contradictory_results(self):
        for data in (b"<testsuite", report('<testcase name="generic/001"><skipped/><failure/></testcase>', tests=1),
                     report('<testcase name=""/>', tests=1), report('<testcase name="generic/001"/>', tests=1, failures=1)):
            with self.subTest(data=data):
                self.assertTrue(parse_xfstests_report(data, {"generic/001"}).diagnostics)


if __name__ == "__main__":
    unittest.main()
