import json
import unittest
import xml.etree.ElementTree as ET

from qualcore.corpus import compatibility_report


def native_report(suite: str, states: tuple[str, ...]) -> tuple[bytes, list[str] | list[list[int]]]:
    ids = ["case1", "case2"]
    if suite in {"tap", "ktap"}:
        lines = ["TAP version 13" if suite == "tap" else "KTAP version 1", f"1..{len(states)}"]
        for i, state in enumerate(states, 1):
            lines.append(f"{'not ok' if state == 'failed' else 'ok'} {i} - case{i}" +
                         (" # SKIP unavailable" if state == "skipped" else ""))
        return "\n".join(lines).encode(), [[1], [2]]
    if suite == "kirk":
        fields = ("passed", "failed", "broken", "skipped", "warnings")
        totals = dict.fromkeys(fields, 0)
        records = []
        for name, state in zip(ids, states, strict=False):
            counts = dict.fromkeys(fields, 0)
            counts[state] = 1
            totals[state] += 1
            status = {"passed": "pass", "failed": "fail", "skipped": "conf"}[state]
            records.append({"test_fqn": name, "status": status, "test": {**counts, "result": status}})
        return json.dumps({"results": records, "stats": totals}).encode(), ids
    if suite == "xfstests":
        names = ["generic/001", "generic/002"]
        root = ET.Element("testsuite", name="xfstests", time="1", tests=str(len(states)),
                          failures=str(states.count("failed")), skipped=str(states.count("skipped")))
        for name, state in zip(names, states, strict=False):
            case = ET.SubElement(root, "testcase", name=name, classname="xfstests.global", time="0")
            if state != "passed":
                ET.SubElement(case, "failure" if state == "failed" else "skipped")
        return ET.tostring(root), names
    root = ET.Element("testsuite", name="Clock", tests=str(len(states)))
    for name, state in zip(ids, states, strict=False):
        case = ET.SubElement(root, "testcase", name=name, status="run")
        if state != "passed":
            ET.SubElement(case, "failure" if state == "failed" else "skipped")
    return ET.tostring(root), [f"Clock.{name}" for name in ids]


class CorpusControls(unittest.TestCase):
    def __init__(self, methodName: str = "runTest", suite: str = "gtest"):
        super().__init__(methodName)
        self.suite = suite

    def __str__(self) -> str:
        return f"{self.suite}.{self._testMethodName}"

    def check_result(self, states: tuple[str, ...], *, valid: bool, exit_code: int = 0) -> None:
        data, names = native_report(self.suite, states)
        result = compatibility_report(self.suite, data, names, exit_code)
        self.assertEqual(result["passed"], valid, result)
        if valid:
            self.assertEqual(result["counts"], {"passed": 2})
        elif len(states) < len(names):
            self.assertEqual(result["counts"]["not_run"], len(names) - len(states))

    def test_complete_native_run(self) -> None:
        self.check_result(("passed", "passed"), valid=True)

    def test_missing_subtest_internally_consistent_with_native_total(self) -> None:
        self.check_result(("passed",), valid=False)

    def test_zero_execution(self) -> None:
        self.check_result((), valid=False)

    def test_all_skipped(self) -> None:
        self.check_result(("skipped", "skipped"), valid=False)

    def test_native_failure_with_successful_wrapper(self) -> None:
        self.check_result(("passed", "failed"), valid=False)

    def test_complete_native_report_with_failed_wrapper(self) -> None:
        self.check_result(("passed", "passed"), valid=False, exit_code=1)


def load_tests(loader: unittest.TestLoader, tests: unittest.TestSuite, pattern: str | None) -> unittest.TestSuite:
    return unittest.TestSuite(CorpusControls(name, suite)
                              for suite in ("gtest", "tap", "ktap", "kirk", "xfstests")
                              for name in loader.getTestCaseNames(CorpusControls))
