import json
import xml.etree.ElementTree as ElementTree
from dataclasses import dataclass, field


@dataclass
class GtestReport:
    tests: int
    skipped: int
    failures: int
    diagnostics: list[str] = field(default_factory=list)
    cases: dict[str, str] = field(default_factory=dict)

    @property
    def zero_execution(self) -> bool:
        return self.tests == 0

    @property
    def all_skipped(self) -> bool:
        return self.tests > 0 and self.skipped == self.tests


def _xml_document(data: bytes) -> dict[str, object]:
    root = ElementTree.fromstring(data)
    if root.tag not in {"testsuites", "testsuite"}:
        raise ValueError("expected testsuites or testsuite")
    suites = []
    for suite in [root] if root.tag == "testsuite" else root.findall("testsuite"):
        cases = []
        for element in suite.findall("testcase"):
            case: dict[str, object] = dict(element.attrib)
            for tag, key in (("failure", "failures"), ("error", "errors"), ("skipped", "skipped")):
                case[key] = element.findall(tag)
            cases.append(case)
        suites.append({**suite.attrib, "testsuite": cases})
    return {**root.attrib, "testsuites": suites}


def _check_counts(record: dict[str, object], outcomes: list[str], xml: bool) -> None:
    for key, count in (("tests", len(outcomes)), ("failures", outcomes.count("failed")),
                       ("skipped", outcomes.count("skipped")), ("errors", outcomes.count("error"))):
        if key not in record:
            continue
        value = record[key]
        if xml and isinstance(value, str) and value.isdecimal():
            value = int(value)
        if type(value) is not int or value != count:
            raise ValueError(f"{key} count {value!r} disagrees with {count} observed")


def _outcome(case: dict[str, object]) -> str:
    status = case.get("status")
    if not isinstance(status, str) or status.lower() not in {"run", "notrun", "skipped", "failed"}:
        raise ValueError(f"unknown testcase status {status!r}")
    result = case.get("result", "")
    if not isinstance(result, str) or result.lower() not in {"", "completed", "skipped", "suppressed"}:
        raise ValueError(f"unknown testcase result {result!r}")
    if case.get("errors"):
        return "error"
    if case.get("failures") or status.lower() == "failed":
        return "failed"
    if status.lower() == "notrun" or result.lower() == "suppressed":
        return "disabled"
    if case.get("skipped") or status.lower() == "skipped" or result.lower() == "skipped":
        return "skipped"
    return "passed"


def parse_gtest_report(data: bytes) -> GtestReport:
    xml = data.lstrip().startswith(b"<")
    outcomes: dict[str, str] = {}
    try:
        document = _xml_document(data) if xml else json.loads(data)
        if not isinstance(document, dict) or not isinstance(document.get("testsuites"), list):
            raise ValueError("expected a testsuites array")
        for suite in document["testsuites"]:
            if not isinstance(suite, dict) or not isinstance(suite.get("testsuite", []), list):
                raise ValueError("expected a testsuite with a testcase array")
            suite_outcomes = []
            for case in suite.get("testsuite", []):
                if not isinstance(case, dict):
                    raise ValueError("expected a testcase object")
                suite_name, case_name = suite.get("name"), case.get("name")
                if not isinstance(suite_name, str) or not suite_name or not isinstance(case_name, str) or not case_name:
                    raise ValueError("missing suite or testcase name")
                identifier = f"{suite_name}.{case_name}"
                if identifier in outcomes:
                    raise ValueError(f"duplicate testcase {identifier}")
                outcome = _outcome(case)
                suite_outcomes.append(outcome)
                outcomes[identifier] = outcome
            _check_counts(suite, suite_outcomes, xml)
        values = list(outcomes.values())
        _check_counts(document, values, xml)
    except (ValueError, ElementTree.ParseError) as error:
        return GtestReport(0, 0, 0, [f"malformed-gtest-report: {error}"])
    report = GtestReport(len(values), values.count("skipped") + values.count("disabled"),
                         values.count("failed") + values.count("error"), cases=outcomes)
    if report.zero_execution:
        report.diagnostics.append("zero-matching-gtests")
    elif report.all_skipped:
        report.diagnostics.append("all-gtests-skipped")
    return report
