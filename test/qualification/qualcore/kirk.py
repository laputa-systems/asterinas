from .util import parse_json


def _count(record: dict[str, object], field: str) -> int:
    count = record.get(field)
    if not isinstance(count, int) or isinstance(count, bool) or count < 0:
        raise ValueError(f"invalid Kirk {field} count")
    return count


def parse_kirk_report(data: bytes) -> dict[str, str]:
    document = parse_json(data)
    if not isinstance(document, dict) or not isinstance(document.get("results"), list):
        raise ValueError("Kirk results are missing")
    totals = dict.fromkeys(("passed", "failed", "broken", "skipped", "warnings"), 0)
    cases: dict[str, str] = {}
    for record in document["results"]:
        if not isinstance(record, dict):
            raise ValueError("invalid Kirk result")
        name = record.get("test_fqn")
        if not isinstance(name, str) or not name or name in cases:
            raise ValueError(f"missing or duplicate Kirk test name {name!r}")
        test = record.get("test")
        status = record.get("status")
        if not isinstance(test, dict) or status not in ("pass", "fail", "brok", "warn", "conf") or test.get("result") != status:
            raise ValueError(f"invalid Kirk outcome for {name}")
        counts = {field: _count(test, field) for field in totals}
        if not any(counts.values()):
            raise ValueError(f"zero Kirk assertions for {name}")
        if status in ("fail", "brok", "warn") or counts["failed"] or counts["broken"] or counts["warnings"]:
            cases[name] = "failed"
        elif counts["passed"] and (counts["skipped"] or status == "conf"):
            cases[name] = "partial"
        elif counts["passed"]:
            cases[name] = "passed"
        else:
            cases[name] = "skipped"
        for field, count in counts.items():
            totals[field] += count
    stats = document.get("stats")
    if not isinstance(stats, dict) or any(_count(stats, field) != total for field, total in totals.items()):
        raise ValueError("Kirk counts disagree with results")
    if not cases:
        raise ValueError("empty Kirk results")
    if all(outcome == "skipped" for outcome in cases.values()):
        raise ValueError("all Kirk tests skipped")
    return cases
