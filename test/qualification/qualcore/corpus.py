import io
import unittest
from collections import Counter
from pathlib import Path
from typing import NotRequired, TypedDict

from .evidence import EvidenceBundle
from .gtest import parse_gtest_report
from .kirk import parse_kirk_report
from .tap import parse_tap_report
from .xfstests import parse_xfstests_report


class NativeCase(TypedDict):
    id: str | list[int]
    outcome: str
    is_leaf: bool
    name: NotRequired[str]
    reason: NotRequired[str]


def compatibility_report(suite: str, data: bytes, selection: object, exit_code: int) -> dict[str, object]:
    if not isinstance(selection, list) or not selection:
        raise ValueError("expected a nonempty list of selected cases")
    diagnostics: list[str] = []
    records: list[NativeCase] = []
    if suite in {"tap", "ktap"}:
        if not all(isinstance(path, list) and path and all(type(n) is int and n > 0 for n in path) for path in selection):
            raise ValueError("TAP selections require positive test-number paths")
        expected = [tuple(path) for path in selection]
        result = parse_tap_report(data, expected_numbers=expected)
        diagnostics.extend(result.diagnostics)
        for number, case in result.numbered_cases.items():
            records.append({"id": list(number), "name": case.name, "outcome": case.outcome,
                            "reason": case.reason, "is_leaf": not case.children})
        for number in expected:
            if number not in result.numbered_cases:
                records.append({"id": list(number), "outcome": "not_run", "is_leaf": True})
        if result.parent_failures:
            diagnostics.append("a TAP parent reported failure")
    else:
        if not all(isinstance(name, str) and name for name in selection):
            raise ValueError("expected selected testcase names")
        if len(set(selection)) != len(selection):
            raise ValueError("duplicate selected testcase")
        if suite == "gtest":
            gtest = parse_gtest_report(data)
            outcomes = gtest.cases
            diagnostics.extend(gtest.diagnostics)
        elif suite == "xfstests":
            xfs = parse_xfstests_report(data, selection)
            outcomes = xfs.cases
            diagnostics.extend(xfs.diagnostics)
        elif suite == "kirk":
            outcomes = parse_kirk_report(data)
            if not outcomes:
                diagnostics.append("empty Kirk results")
            elif all(value == "skipped" for value in outcomes.values()):
                diagnostics.append("all Kirk tests skipped")
        else:
            raise ValueError(f"unknown suite format {suite!r}")
        if suite != "xfstests":
            diagnostics.extend(f"missing case {name}" for name in sorted(set(selection) - outcomes.keys()))
            diagnostics.extend(f"unexpected case {name}" for name in sorted(outcomes.keys() - set(selection)))
        for name, outcome in outcomes.items():
            records.append({"id": name, "outcome": outcome, "is_leaf": True})
        for name in selection:
            if name not in outcomes:
                records.append({"id": name, "outcome": "not_run", "is_leaf": True})
    counts = Counter(record["outcome"] for record in records if record["is_leaf"])
    return {"format": suite, "selected": len(selection), "wrapper_exit": exit_code, "cases": records,
            "counts": dict(counts), "diagnostics": diagnostics,
            "passed": exit_code == 0 and not diagnostics and counts == {"passed": len(selection)}}


def run_corpus_controls(repo: Path) -> int:
    formats = ("gtest", "tap", "ktap", "kirk", "xfstests")
    controls = (
        "complete_native_run", "missing_subtest_internally_consistent_with_native_total",
        "zero_execution", "all_skipped", "native_failure_with_successful_wrapper",
        "complete_native_report_with_failed_wrapper",
    )
    selected = [f"{fmt}.test_{control}" for fmt in formats for control in controls]
    loader = unittest.defaultTestLoader
    discovered = loader.discover(str(repo / "test/qualification/tests"), pattern="test_corpus.py")
    observed = []

    def enumerate_tests(test: unittest.TestSuite | unittest.TestCase) -> None:
        if isinstance(test, unittest.TestSuite):
            for child in test:
                enumerate_tests(child)
        else:
            observed.append(str(test))

    enumerate_tests(discovered)
    if sorted(observed) != sorted(selected):
        raise ValueError(f"corpus control selection mismatch: expected {selected}, discovered {observed}")
    bundle = EvidenceBundle.create(repo / "target/qualification")
    stream = io.StringIO()
    result = unittest.TextTestRunner(stream=stream, verbosity=2).run(discovered)
    bundle.register_artifact("native-report-controls.txt", stream.getvalue().encode())
    passed = result.wasSuccessful() and result.testsRun == len(selected) and not result.skipped
    bundle.publish_report({"profile": "corpus-smoke", "run_id": bundle.run_id, "selected": selected,
                           "executed": result.testsRun, "passed": passed})
    print(stream.getvalue(), end="")
    print(f"Report: {bundle.report_path}")
    return 0 if passed else 1
