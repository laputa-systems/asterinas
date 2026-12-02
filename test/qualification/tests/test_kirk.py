import json
import unittest

from qualcore.kirk import parse_kirk_report


def report(*results: tuple[str, str, str]) -> bytes:
    stats = dict.fromkeys(("passed", "failed", "broken", "skipped", "warnings"), 0)
    records = []
    for name, status, field in results:
        counts = dict.fromkeys(stats, 0)
        counts[field] = 1
        records.append({"test_fqn": name, "status": status, "test": {**counts, "result": status}})
        stats[field] += 1
    return json.dumps({"results": records, "stats": stats}).encode()


class KirkTests(unittest.TestCase):
    def test_preserves_each_native_outcome(self) -> None:
        data = report(("open01", "pass", "passed"), ("open02", "brok", "broken"), ("open03", "conf", "skipped"))
        self.assertEqual(parse_kirk_report(data), {"open01": "passed", "open02": "failed", "open03": "skipped"})

    def test_inconsistent_totals_do_not_hide_missing_case(self) -> None:
        data = json.loads(report(("open01", "pass", "passed"), ("open02", "fail", "failed")))
        data["results"].pop()
        with self.assertRaisesRegex(ValueError, "counts disagree"):
            parse_kirk_report(json.dumps(data).encode())

    def test_duplicate_case_cannot_replace_missing_case(self) -> None:
        with self.assertRaisesRegex(ValueError, "duplicate"):
            parse_kirk_report(report(("open01", "pass", "passed"), ("open01", "pass", "passed")))

    def test_partial_skip_does_not_pass_the_whole_case(self) -> None:
        data = json.loads(report(("open01", "conf", "skipped")))
        data["results"][0]["test"]["passed"] = 1
        data["stats"]["passed"] = 1
        self.assertEqual(parse_kirk_report(json.dumps(data).encode()), {"open01": "partial"})

    def test_no_execution(self) -> None:
        with self.assertRaisesRegex(ValueError, "empty"):
            parse_kirk_report(report())
        with self.assertRaisesRegex(ValueError, "all Kirk tests skipped"):
            parse_kirk_report(report(("open01", "conf", "skipped")))
