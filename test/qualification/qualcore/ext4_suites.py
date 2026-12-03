# SPDX-License-Identifier: MPL-2.0
import base64
import binascii
from collections.abc import Mapping

from .tap import parse_tap_report
from .xfstests import parse_xfstests_report


def read_suite_reports(console: str, suite: str, selection: Mapping[str, int]) -> tuple[dict[str, bytes], list[str]]:
    if suite not in {"pjdfstest", "xfstests"} or not selection:
        raise ValueError(f"invalid native suite selection: {suite}")
    expected = set(selection) if suite == "pjdfstest" else {"xunit"}
    reports: dict[str, bytes] = {}
    diagnostics: list[str] = []
    name = None
    lines: list[str] = []
    for line in console.splitlines():
        if line.startswith("EXT4_REPORT_BEGIN "):
            if name is not None:
                diagnostics.append(f"incomplete native report {name}")
            name = line.removeprefix("EXT4_REPORT_BEGIN ")
            lines = []
        elif line == "EXT4_REPORT_END":
            if name not in expected or name in reports:
                diagnostics.append(f"unexpected or duplicate native report {name!r}")
            else:
                try:
                    reports[name] = base64.b64decode("".join(lines), validate=True)
                except (ValueError, binascii.Error):
                    diagnostics.append(f"invalid base64 in native report {name}")
            name = None
        elif name is not None:
            lines.append(line)
    if name is not None:
        diagnostics.append(f"incomplete native report {name}")
    for missing in sorted(expected - reports.keys()):
        diagnostics.append(f"missing native report {missing}")
    for name, data in reports.items():
        if suite == "pjdfstest":
            numbers = [(i,) for i in range(1, selection[name] + 1)]
            tap = parse_tap_report(data, expected_numbers=numbers)
            diagnostics.extend(f"{name}: {message}" for message in tap.diagnostics)
            if tap.bailout or tap.tests != len(numbers) or any(case.outcome != "passed" for case in tap.numbered_cases.values()):
                diagnostics.append(f"{name}: expected {len(numbers)} passing TAP assertions")
        else:
            xunit = parse_xfstests_report(data, selection)
            diagnostics.extend(xunit.diagnostics)
            if xunit.failures or xunit.skipped:
                diagnostics.append("xfstests reported failed or skipped cases")
    return reports, diagnostics
