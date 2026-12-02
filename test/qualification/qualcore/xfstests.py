import math
import re
import xml.etree.ElementTree as ElementTree
from collections.abc import Collection
from dataclasses import dataclass, field


@dataclass
class XfstestsReport:
    tests: int = 0
    skipped: int = 0
    failures: int = 0
    diagnostics: list[str] = field(default_factory=list)
    cases: dict[str, str] = field(default_factory=dict)

    @property
    def zero_execution(self) -> bool:
        return self.tests == 0

    @property
    def all_skipped(self) -> bool:
        return self.tests > 0 and self.skipped == self.tests


def parse_xfstests_report(data: bytes | None, expected: Collection[str]) -> XfstestsReport:
    if data is None:
        return XfstestsReport(diagnostics=["missing-xfstests-report"])
    try:
        root = ElementTree.fromstring(data)
        if root.tag != "testsuite" or root.get("name") != "xfstests":
            raise ValueError("expected xfstests testsuite")
        duration = root.get("time", "")
        if not duration or not math.isfinite(float(duration)) or float(duration) < 0:
            raise ValueError("missing or invalid completion time")
        cases: dict[str, str] = {}
        for case in root.findall("testcase"):
            name = case.get("name", "")
            if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", name):
                raise ValueError(f"invalid testcase name {name!r}")
            if name in cases:
                raise ValueError(f"duplicate testcase {name}")
            failures = case.findall("failure")
            skipped = case.findall("skipped")
            if len(failures) > 1 or len(skipped) > 1 or (failures and skipped) or case.findall("error"):
                raise ValueError(f"invalid testcase outcome {name}")
            cases[name] = "failed" if failures else "skipped" if skipped else "passed"
        outcomes = list(cases.values())
        for key, observed in (("tests", len(outcomes)), ("failures", outcomes.count("failed")),
                              ("skipped", outcomes.count("skipped"))):
            declared = root.get(key, "")
            if not declared.isascii() or not declared.isdecimal() or int(declared) != observed:
                raise ValueError(f"{key} count {declared!r} disagrees with {observed} observed")
    except (ValueError, ElementTree.ParseError) as error:
        return XfstestsReport(diagnostics=[f"malformed-xfstests-report: {error}"])

    result = XfstestsReport(len(outcomes), outcomes.count("skipped"), outcomes.count("failed"), cases=cases)
    missing = sorted(set(expected) - cases.keys())
    unexpected = sorted(cases.keys() - set(expected))
    if missing:
        result.diagnostics.append(f"missing-xfstests: {', '.join(missing)}")
    if unexpected:
        result.diagnostics.append(f"unexpected-xfstests: {', '.join(unexpected)}")
    if result.zero_execution:
        result.diagnostics.append("zero-matching-xfstests")
    elif result.all_skipped:
        result.diagnostics.append("all-xfstests-skipped")
    return result
