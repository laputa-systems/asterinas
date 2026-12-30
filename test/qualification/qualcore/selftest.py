import copy
import ctypes
import errno
import json
import os
import shutil
import signal
import struct
import subprocess
import sys
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass, replace
from functools import partialmethod
from pathlib import Path
from unittest import mock

from . import linux_cgroup as linux_cgroup_module
from . import supervisor as supervisor_module
from .accounting import CaseOutcome, RoleResult, reconcile
from .adapter import (
    LOG_DISCARD_FLAG,
    LOG_FLUSH_FLAG,
    LOG_MARK_FLAG,
    WRITE_LOG_ENTRY_SIZE,
    WRITE_LOG_MAGIC,
    WRITE_LOG_VERSION,
    initialize_blklogwrites,
    validate_blklogwrites,
)
from .compare import compare_value, verify_comparison_claim
from .errors import EvidenceError, ManifestError
from .evidence import EvidenceBundle
from . import lock as lock_module
from .gtest import parse_gtest_report
from .linux_cgroup import BACKEND as LINUX_CGROUP_BACKEND, CgroupError, CgroupUnavailable, RunCgroup, delegated_cgroup, process_is_live
from .lock import _probe_rebuild_required, asterinas_source_tree_hash
from .manifest import Selection, load_case_index, load_case_manifest, load_profile
from .qemu import QemuError
from .persistence import (
    durable_writes,
    enumerate_crash_cuts,
    is_data_write,
    omitted_sync_detected,
    parse_records,
    reconstruct_after_flush,
    reconstruct_cut,
    torn_cuts,
)
from .results import ResultContext, ingest_result_stream, make_result_line
from .runner import (
    BackendEvidence,
    RunFailure,
    RunSnapshot,
    RunState,
    _observed_values,
    assert_selection_snapshot,
    create_snapshot,
    evaluate_case,
    expected_storage_writes,
    finalize_run,
    persistence_cut_failures,
    run_crash_cut_case,
    verify_backend_identity,
    verify_copied_input_hashes,
)
from .supervisor import _EXEC_RELEASE_BYTE, _EXEC_WRAPPER, Supervisor, _teardown_backend, is_full_disk_error
from .util import sha256_bytes


@dataclass
class ControlResult:
    name: str
    detected: bool
    detail: str


def _selection(repo: Path) -> Selection:
    qualification = repo / "test" / "qualification"
    case_index = load_case_index([qualification / "contracts" / "core" / "echo.json"])
    return load_profile("lc02-selftest", qualification / "profiles", case_index)


def _valid_records(selection: Selection, run_id: str) -> list[dict]:
    now = time.time()
    case_id = selection.case_ids[0]
    common = {
        "case_id": case_id,
        "manifest_hash": selection.manifest_hash,
        "payload_hash": selection.payload_hash,
    }
    return [
        {
            **common,
            "sequence": 1,
            "kind": "start",
            "emitted_at": now,
        },
        {
            **common,
            "sequence": 2,
            "kind": "subtest",
            "subtest": "echo",
            "status": "pass",
            "emitted_at": now,
            "assertions": [
                {"id": "errno", "value": 0},
                {"id": "bytes", "value": "aGVsbG8K"},
                {"id": "permission", "value": "allow"},
            ],
        },
        {
            **common,
            "sequence": 3,
            "kind": "final",
            "status": "pass",
            "emitted_at": now,
            "subtests_completed": 1,
            "assertions_completed": 3,
            "artifacts": [{"name": "stdout.log", "sha256": sha256_bytes(b"lc02 selftest\n"), "size": len(b"lc02 selftest\n")}],
        },
    ]


def _stream(run_id: str, nonce: str, records: list[dict]) -> str:
    return "".join(make_result_line(run_id, nonce, record) for record in records)


def _context(selection: Selection, run_id: str, nonce: str) -> ResultContext:
    return ResultContext(
        run_id=run_id,
        nonce=nonce,
        manifest_hash=selection.manifest_hash,
        payload_hash=selection.payload_hash,
        cases=selection.case_map,
        max_age_seconds=300,
        now=time.time(),
    )


def _first_matching(categories: list[str], category: str) -> str:
    for item in categories:
        if item.startswith(category + ":"):
            return item
    return "no diagnostic"


def _blklog_fixture(
    path: Path,
    entries: list[tuple[int, int, int]],
    declared: int | None = None,
    sector_size: int = 512,
    magic: int = WRITE_LOG_MAGIC,
    version: int = WRITE_LOG_VERSION,
) -> Path:
    header = struct.pack("<QQQI", magic, version, len(entries) if declared is None else declared, sector_size)
    data = bytearray(header + b"\0" * (sector_size - len(header)))
    for sector, nr_sectors, flags in entries:
        data.extend(struct.pack("<QQQQ", sector, nr_sectors, flags, 0))
        data.extend(b"\0" * (sector_size - WRITE_LOG_ENTRY_SIZE))
        if not (flags & LOG_DISCARD_FLAG):
            data.extend(b"\xAB" * min(nr_sectors * sector_size, 4096))
    path.write_bytes(data)
    return path


def _render_os_errors(errors: list[OSError]) -> str:
    return "; ".join(f"errno={error.errno} {error.strerror or error}" for error in errors)


def _wrapper_probe(release_payload: bytes | None) -> tuple[int, bytes]:
    release_read, release_write = os.pipe()
    error_read, error_write = os.pipe()
    try:
        process = subprocess.Popen(
            [
                sys.executable,
                "-c",
                _EXEC_WRAPPER,
                str(release_read),
                str(error_write),
                sys.executable,
                "-c",
                "print('target-execed')",
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            pass_fds=(release_read, error_write),
        )
    except BaseException:
        for fd in (release_read, release_write, error_read, error_write):
            try:
                os.close(fd)
            except OSError:
                pass
        raise
    os.close(release_read)
    os.close(error_write)
    try:
        if release_payload is not None:
            os.write(release_write, release_payload)
    finally:
        try:
            os.close(release_write)
        except OSError:
            pass
    try:
        stdout, _ = process.communicate(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
        os.close(error_read)
        raise
    os.close(error_read)
    return process.returncode, stdout


def _scan_token_pids(token: str) -> list[int]:
    completed = subprocess.run(
        ["ps", "-eo", "pid=", "-o", "args="],
        capture_output=True,
        text=True,
        timeout=2,
        check=False,
    )
    if completed.returncode != 0:
        raise RuntimeError(f"survivor scan exited {completed.returncode}")
    pids: list[int] = []
    for line in completed.stdout.splitlines():
        fields = line.strip().split(None, 1)
        if len(fields) != 2 or token not in fields[1]:
            continue
        pid = int(fields[0])
        if pid != os.getpid():
            pids.append(pid)
    return pids


def _linux_process_alive(pid: int, start_ticks: str) -> bool:
    try:
        fields = Path(f"/proc/{pid}/stat").read_text(encoding="ascii").rsplit(")", 1)[1].split()
    except FileNotFoundError:
        return False
    return fields[19] == start_ticks and process_is_live(pid)


_PR_SET_CHILD_SUBREAPER = 36


def _set_child_subreaper(enabled: bool) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    unused = ctypes.c_ulong(0)
    if libc.prctl(_PR_SET_CHILD_SUBREAPER, ctypes.c_ulong(int(enabled)), unused, unused, unused) != 0:
        error = ctypes.get_errno()
        raise OSError(error, f"prctl(PR_SET_CHILD_SUBREAPER, {int(enabled)}): {os.strerror(error)}")


def selftest_main() -> int:
    repo = Path(__file__).resolve().parents[3]
    qualification_root = repo / "target" / "qualification"
    bundle = EvidenceBundle.create(qualification_root)
    run_id = bundle.run_id
    nonce = "selftest-nonce"
    controls: list[ControlResult] = []
    checks: list[str] = []
    internal_failures: list[str] = []

    print(f"LC-02 selftest evidence: {bundle.root}")

    try:
        selection = _selection(repo)
    except Exception as error:
        print(f"INTERNAL-FAIL manifest fixture: {error}")
        return 2

    def evaluate(name: str, function: Callable[[], tuple[bool, str]]) -> None:
        try:
            detected, detail = function()
        except Exception as error:
            detected = False
            detail = f"control harness raised {type(error).__name__}: {error}"
        controls.append(ControlResult(name, detected, detail))

    def ingestion_control(category: str, mutate: Callable[[list[dict], str], str]) -> tuple[bool, str]:
        records = copy.deepcopy(valid_records)
        text = mutate(records, _stream(run_id, nonce, records))
        ingestion = ingest_result_stream(text, _context(selection, run_id, nonce))
        rendered = ingestion.rendered()
        return ingestion.has(category), _first_matching(rendered, category) if ingestion.has(category) else "; ".join(rendered) or "no diagnostics"

    valid_records = _valid_records(selection, run_id)
    valid_ingestion = ingest_result_stream(_stream(run_id, nonce, valid_records), _context(selection, run_id, nonce))
    if valid_ingestion.diagnostics:
        internal_failures.append("valid result fixture produced diagnostics: " + "; ".join(valid_ingestion.rendered()))
    else:
        checks.append("run-bound positive result fixture accepted")

    outcomes = [
        CaseOutcome(
            selection.case_ids[0],
            "PASS",
            (
                RoleResult("candidate", "pass"),
                RoleResult("reference", "pass"),
                RoleResult("comparator", "pass"),
                RoleResult("validator", "pass"),
            ),
        )
    ]
    accounting = reconcile(selection.case_ids, outcomes)
    if accounting.balanced and not accounting.diagnostics and accounting.counts["PASS"] == 1:
        checks.append("terminal accounting balanced with distinct roles")
    else:
        internal_failures.append("positive terminal accounting failed")

    normalized_match = compare_value("bytes", "aGVsbG8K", b"hello\r\n", "normalized", ("unicode-newlines",)).matched
    invariant_match = (
        compare_value("errno", {"nonzero": True}, 1, "invariant").matched
        and compare_value("bytes", {"length": 6}, b"hello\n", "invariant").matched
        and compare_value("permission", {"one_of": ["allow", "deny"]}, "deny", "invariant").matched
        and compare_value("integer", {"nonnegative": True}, 7, "invariant").matched
        and not compare_value("integer", {"nonnegative": True}, -1, "invariant").matched
        and not compare_value("integer", {"nonnegative": True}, True, "invariant").matched
        and not compare_value("integer", {"nonnegative": 1}, 7, "invariant").matched
        and not compare_value("integer", {"nonnegative": True, "at_most": 9}, 7, "invariant").matched
        and compare_value("integer", {"one_of": [3, 7]}, 7, "invariant").matched
        and not compare_value("integer", {"one_of": [3, 7]}, 5, "invariant").matched
        and not compare_value("integer", {"one_of": [1]}, True, "invariant").matched
        and not compare_value("integer", {"one_of": []}, 7, "invariant").matched
    )
    if normalized_match and invariant_match:
        checks.append("normalized and invariant comparator primitives match valid values")
    else:
        internal_failures.append("normalized or invariant comparator positive check failed")

    validation_dir = bundle.work_dir / "validation-profiles"
    validation_dir.mkdir(parents=True, exist_ok=True)
    case_index = load_case_index([repo / "test" / "qualification" / "contracts" / "core" / "echo.json"])
    for profile_name, cases in (("unknown-case-profile", ["core.missing"]), ("duplicate-case-profile", [selection.case_ids[0], selection.case_ids[0]])):
        (validation_dir / f"{profile_name}.json").write_text(
            json.dumps({"schema": 1, "name": profile_name, "inherits": [], "cases": cases, "excludes": []}),
            encoding="utf-8",
        )
    try:
        load_profile("unknown-case-profile", validation_dir, case_index)
        internal_failures.append("manifest loader accepted an unknown case")
    except ManifestError:
        pass
    try:
        load_profile("duplicate-case-profile", validation_dir, case_index)
        internal_failures.append("manifest loader accepted a duplicate case")
    except ManifestError:
        pass
    if not any(item.startswith("manifest loader accepted") for item in internal_failures):
        checks.append("manifest loading validates inherited selection, unknown cases, and duplicate cases")

    def empty_selection() -> tuple[bool, str]:
        profile_dir = bundle.work_dir / "empty-profiles"
        profile_dir.mkdir(parents=True, exist_ok=True)
        (profile_dir / "empty.json").write_text(
            json.dumps({"schema": 1, "name": "empty", "inherits": [], "cases": [], "excludes": []}),
            encoding="utf-8",
        )
        try:
            case_index = load_case_index([repo / "test" / "qualification" / "contracts" / "core" / "echo.json"])
            load_profile("empty", profile_dir, case_index)
        except ManifestError as error:
            return "empty selection" in str(error), str(error)
        return False, "empty profile was accepted"

    evaluate("empty-selection", empty_selection)

    def zero_gtests() -> tuple[bool, str]:
        report = parse_gtest_report(b'<testsuites tests="0" failures="0" skipped="0"><testsuite name="empty" tests="0" failures="0" skipped="0"/></testsuites>')
        return "zero-matching-gtests" in report.diagnostics, ", ".join(report.diagnostics) or "no diagnostics"

    evaluate("gtest-zero-matching", zero_gtests)

    def all_skipped() -> tuple[bool, str]:
        report = parse_gtest_report(
            b'<testsuites tests="2" failures="0" skipped="2"><testsuite name="skip" tests="2" failures="0" skipped="2">'
            b'<testcase name="a" status="skipped"/><testcase name="b" status="skipped"/></testsuite></testsuites>'
        )
        return "all-gtests-skipped" in report.diagnostics, ", ".join(report.diagnostics) or "no diagnostics"

    evaluate("gtest-all-skipped", all_skipped)

    def missing_gtest() -> tuple[bool, str]:
        report = parse_gtest_report(
            b'<testsuites tests="2"><testsuite name="Clock" tests="2">'
            b'<testcase name="Forward" status="run"/></testsuite></testsuites>'
        )
        return bool(report.diagnostics), ", ".join(report.diagnostics) or "missing gtest counted"

    def failed_gtest_json() -> tuple[bool, str]:
        report = parse_gtest_report(
            b'{"tests":1,"failures":1,"testsuites":[{"name":"Clock","tests":1,"failures":1,'
            b'"testsuite":[{"name":"Forward","status":"RUN","result":"COMPLETED",'
            b'"failures":[{"failure":"clock went backwards"}]}]}]}'
        )
        return report.failures == 1 and not report.diagnostics, f"observed {report.failures} failures"

    evaluate("gtest-missing-case", missing_gtest)
    evaluate("gtest-json-assertion-failure", failed_gtest_json)

    evaluate(
        "unknown-case",
        lambda: ingestion_control(
            "unknown-case",
            lambda records, text: text + make_result_line(
                run_id,
                nonce,
                {
                    "case_id": "core.unknown",
                    "sequence": 4,
                    "kind": "final",
                    "status": "pass",
                    "manifest_hash": selection.manifest_hash,
                    "payload_hash": selection.payload_hash,
                    "emitted_at": time.time(),
                    "subtests_completed": 0,
                    "assertions_completed": 0,
                },
            ),
        ),
    )

    def duplicate_case() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            duplicate = copy.deepcopy(records[-1])
            duplicate["sequence"] = 4
            return text + make_result_line(run_id, nonce, duplicate)

        return ingestion_control("duplicate-case-record", mutate)

    evaluate("duplicate-case", duplicate_case)

    evaluate(
        "missing-subtest",
        lambda: ingestion_control(
            "missing-subtest",
            lambda records, text: _stream(run_id, nonce, [record for record in records if record["kind"] != "subtest"]),
        ),
    )

    def missing_assertion() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            for record in records:
                if record["kind"] == "subtest":
                    record["assertions"] = [item for item in record["assertions"] if item["id"] != "permission"]
            return _stream(run_id, nonce, records)

        return ingestion_control("missing-assertion", mutate)

    evaluate("missing-assertion", missing_assertion)

    evaluate(
        "missing-final-record",
        lambda: ingestion_control(
            "missing-final-record",
            lambda records, text: _stream(run_id, nonce, [record for record in records if record["kind"] != "final"]),
        ),
    )
    evaluate(
        "missing-start-record",
        lambda: ingestion_control(
            "missing-start-record",
            lambda records, text: _stream(run_id, nonce, [record for record in records if record["kind"] != "start"]),
        ),
    )

    def duplicate_start() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            duplicate = copy.deepcopy(records[0])
            duplicate["sequence"] = 4
            return text + make_result_line(run_id, nonce, duplicate)

        return ingestion_control("duplicate-start-record", mutate)

    evaluate("duplicate-start-record", duplicate_start)

    def future_timestamp() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[-1]["emitted_at"] = time.time() + 3600
            return _stream(run_id, nonce, records)

        return ingestion_control("future-timestamp", mutate)

    evaluate("future-timestamp", future_timestamp)

    def missing_required_artifact() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[-1]["artifacts"] = []
            return _stream(run_id, nonce, records)

        return ingestion_control("missing-required-artifact", mutate)

    evaluate("missing-required-artifact", missing_required_artifact)

    evaluate(
        "malformed-output",
        lambda: ingestion_control("malformed-output", lambda records, text: text + f"QUAL {run_id} {nonce} {{bad json}}\n"),
    )
    evaluate(
        "truncated-output",
        lambda: ingestion_control("truncated-output", lambda records, text: text + f"QUAL {run_id} {nonce} {{\"case_id\":\"core.echo-probe\"," + "\n"),
    )

    def stale_log() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            for record in records:
                if record["kind"] == "final":
                    record["emitted_at"] = time.time() - 3600
            return _stream(run_id, nonce, records)

        return ingestion_control("stale-log", mutate)

    evaluate("stale-log", stale_log)
    evaluate(
        "wrong-run-id",
        lambda: ingestion_control("wrong-run-id", lambda records, text: text.replace(f"QUAL {run_id}", "QUAL wrong-run", 1)),
    )

    def wrong_payload_hash() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["payload_hash"] = "0" * 64
            return _stream(run_id, nonce, records)

        return ingestion_control("wrong-payload-hash", mutate)

    evaluate("wrong-payload-hash", wrong_payload_hash)

    def wrong_manifest_hash() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["manifest_hash"] = "0" * 64
            return _stream(run_id, nonce, records)

        return ingestion_control("wrong-manifest-hash", mutate)

    evaluate("wrong-manifest-hash", wrong_manifest_hash)

    def nonfinite_timestamp() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["emitted_at"] = float("nan")
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("nonfinite-emitted-at", nonfinite_timestamp)

    def infinite_timestamp() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["emitted_at"] = float("inf")
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("infinite-emitted-at", infinite_timestamp)

    def non_string_case_id() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["case_id"] = 4
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("non-string-case-id", non_string_case_id)

    def unhashable_case_id() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[0]["case_id"] = []
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("unhashable-case-id", unhashable_case_id)

    def final_status_wrong_type() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            records[-1]["status"] = []
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("final-status-wrong-type", final_status_wrong_type)

    def assertion_without_value() -> tuple[bool, str]:
        def mutate(records: list[dict], text: str) -> str:
            for record in records:
                if record["kind"] == "subtest":
                    for assertion in record["assertions"]:
                        assertion.pop("value", None)
            return _stream(run_id, nonce, records)

        return ingestion_control("malformed-output", mutate)

    evaluate("assertion-without-value", assertion_without_value)

    def nonfinite_deadline() -> tuple[bool, str]:
        contract_text = (repo / "test" / "qualification" / "contracts" / "core" / "echo.json").read_text(encoding="utf-8")
        details: list[str] = []
        rejected_all = True
        for literal in ("NaN", "Infinity"):
            mutated = contract_text.replace('"deadline_seconds": 2', f'"deadline_seconds": {literal}')
            if literal not in mutated:
                return False, "contract fixture did not carry a numeric deadline to mutate"
            path = bundle.work_dir / f"nonfinite-deadline-{literal.lower()}.json"
            path.write_text(mutated, encoding="utf-8")
            try:
                load_case_manifest(path)
            except (ManifestError, ValueError) as error:
                details.append(f"{literal} rejected")
            else:
                rejected_all = False
                details.append(f"{literal} accepted")
        return rejected_all, "; ".join(details)

    evaluate("manifest-nonfinite-deadline", nonfinite_deadline)

    evaluate(
        "wrong-errno",
        lambda: (
            not compare_value("errno", 0, 1).matched,
            compare_value("errno", 0, 1).detail,
        ),
    )
    evaluate(
        "wrong-bytes",
        lambda: (
            not compare_value("bytes", "aGVsbG8K", "Z29vZGJ5ZQo=").matched,
            compare_value("bytes", "aGVsbG8K", "Z29vZGJ5ZQo=").detail,
        ),
    )
    evaluate(
        "wrong-permission-decision",
        lambda: (
            not compare_value("permission", "allow", "deny").matched,
            compare_value("permission", "allow", "deny").detail,
        ),
    )
    evaluate(
        "wrong-comparator-result",
        lambda: (
            not verify_comparison_claim("errno", 0, 1, claimed_match=True),
            "claimed match is contradicted by recomputation",
        ),
    )

    def errno_hermetic_linux() -> tuple[bool, str]:
        positive = (
            compare_value("errno", "EAGAIN", 11).matched
            and compare_value("errno", "EDEADLK", 35).matched
            and compare_value("errno", "EOPNOTSUPP", 95).matched
        )
        negative = (
            compare_value("errno", "EAGAIN", 35).matched
            or compare_value("errno", "EDEADLK", 11).matched
            or compare_value("errno", "EOPNOTSUPP", 102).matched
        )
        detail = (
            f"EAGAIN=11 {compare_value('errno', 'EAGAIN', 11).matched} "
            f"EDEADLK=35 {compare_value('errno', 'EDEADLK', 35).matched} "
            f"EOPNOTSUPP=95 {compare_value('errno', 'EOPNOTSUPP', 95).matched} "
            f"host-valued mismatches rejected: {not negative}"
        )
        return positive and not negative, detail

    evaluate("errno-hermetic-linux", errno_hermetic_linux)

    def errno_unknown_name_no_match() -> tuple[bool, str]:
        invariant = compare_value("errno", {"one_of": ["ENOT_A_REAL_ERRNO"]}, None, "invariant")
        exact = compare_value("errno", "ENOT_A_REAL_ERRNO", "ENOT_A_REAL_ERRNO")
        detail = f"invariant matched={invariant.matched} exact matched={exact.matched}"
        return not invariant.matched and not exact.matched, detail

    evaluate("errno-unknown-name-no-match", errno_unknown_name_no_match)

    def errno_boolean_no_match() -> tuple[bool, str]:
        true_matches = compare_value("errno", 1, True).matched or compare_value("errno", True, 1).matched
        false_matches = compare_value("errno", 0, False).matched or compare_value("errno", False, 0).matched
        invariant = compare_value("errno", {"one_of": [True]}, 1, "invariant").matched
        detail = f"true matched={true_matches} false matched={false_matches} invariant bool matched={invariant}"
        return not true_matches and not false_matches and not invariant, detail

    evaluate("errno-boolean-no-match", errno_boolean_no_match)

    def accounting_missing_outcome() -> tuple[bool, str]:
        result = reconcile(selection.case_ids, [])
        detail = "; ".join(item.render() for item in result.diagnostics)
        return result.has("contradiction") and not result.balanced, detail or "no diagnostics"

    evaluate("accounting-missing-outcome", accounting_missing_outcome)

    def accounting_missing_pass_role() -> tuple[bool, str]:
        outcome = CaseOutcome(
            selection.case_ids[0],
            "PASS",
            (RoleResult("candidate", "pass"), RoleResult("comparator", "pass")),
        )
        result = reconcile(selection.case_ids, [outcome])
        detail = "; ".join(item.render() for item in result.diagnostics)
        return result.has("contradiction"), detail or "no diagnostics"

    evaluate("accounting-pass-missing-role", accounting_missing_pass_role)

    def accounting_fail_all_pass() -> tuple[bool, str]:
        outcome = CaseOutcome(
            selection.case_ids[0],
            "FAIL",
            (
                RoleResult("candidate", "pass"),
                RoleResult("reference", "pass"),
                RoleResult("comparator", "pass"),
                RoleResult("validator", "pass"),
            ),
        )
        result = reconcile(selection.case_ids, [outcome])
        detail = "; ".join(item.render() for item in result.diagnostics)
        return result.has("contradiction"), detail or "no diagnostics"

    evaluate("accounting-fail-all-pass", accounting_fail_all_pass)

    def accounting_contradiction(disposition: str, roles: tuple[RoleResult, ...]) -> tuple[bool, str]:
        outcome = CaseOutcome(selection.case_ids[0], disposition, roles)
        result = reconcile(selection.case_ids, [outcome])
        detail = "; ".join(item.render() for item in result.diagnostics)
        return result.has("contradiction"), detail or "no diagnostics"

    evaluate(
        "accounting-reference-failure-pass",
        lambda: accounting_contradiction(
            "REFERENCE_FAILURE",
            (RoleResult("candidate", "fail"), RoleResult("reference", "pass"), RoleResult("comparator", "fail"), RoleResult("validator", "pass")),
        ),
    )
    evaluate(
        "accounting-fail-comparator-pass",
        lambda: accounting_contradiction(
            "FAIL",
            (RoleResult("candidate", "fail"), RoleResult("reference", "pass"), RoleResult("comparator", "pass"), RoleResult("validator", "pass")),
        ),
    )
    for disposition, candidate_status in (
        ("TIMEOUT", "timeout"),
        ("PANIC", "panic"),
        ("HARNESS_ERROR", "harness-error"),
    ):
        evaluate(
            f"accounting-{disposition.lower().replace('_', '-')}-comparator-pass",
            lambda disposition=disposition, candidate_status=candidate_status: accounting_contradiction(
                disposition,
                (
                    RoleResult("candidate", candidate_status),
                    RoleResult("reference", "pass"),
                    RoleResult("comparator", "pass"),
                    RoleResult("validator", "pass"),
                ),
            ),
        )
    evaluate(
        "accounting-reference-failure-comparator-pass",
        lambda: accounting_contradiction(
            "REFERENCE_FAILURE",
            (
                RoleResult("candidate", "fail"),
                RoleResult("reference", "fail"),
                RoleResult("comparator", "pass"),
                RoleResult("validator", "fail"),
            ),
        ),
    )
    evaluate(
        "accounting-timeout-missing-evidence",
        lambda: accounting_contradiction(
            "TIMEOUT",
            (RoleResult("reference", "not-required"), RoleResult("comparator", "fail"), RoleResult("validator", "not-required")),
        ),
    )
    evaluate(
        "accounting-panic-wrong-evidence",
        lambda: accounting_contradiction(
            "PANIC",
            (RoleResult("candidate", "pass"), RoleResult("reference", "not-required"), RoleResult("comparator", "fail"), RoleResult("validator", "pass")),
        ),
    )
    evaluate(
        "accounting-harness-missing-evidence",
        lambda: accounting_contradiction(
            "HARNESS_ERROR",
            (RoleResult("reference", "not-required"), RoleResult("comparator", "fail"), RoleResult("validator", "pass")),
        ),
    )

    all_pass_roles = (
        RoleResult("candidate", "pass"),
        RoleResult("reference", "pass"),
        RoleResult("comparator", "pass"),
        RoleResult("validator", "pass"),
    )
    xpass_result = reconcile(
        selection.case_ids,
        [CaseOutcome(selection.case_ids[0], "XPASS", all_pass_roles)],
    )
    if not xpass_result.has("contradiction"):
        checks.append("XPASS accounting accepts executed pass evidence")
    else:
        internal_failures.append("XPASS with executed pass evidence was contradicted")

    for disposition, control_name in (
        ("NOT_RUN", "accounting-not-run-all-pass"),
        ("XFAIL", "accounting-xfail-all-pass"),
        ("SKIP_PREREQUISITE", "accounting-skip-prerequisite-all-pass"),
        ("UNSUPPORTED", "accounting-unsupported-all-pass"),
    ):
        evaluate(
            control_name,
            lambda disposition=disposition: accounting_contradiction(disposition, all_pass_roles),
        )

    for disposition, control_name in (
        ("NOT_RUN", "accounting-not-run-candidate-pass"),
        ("XFAIL", "accounting-xfail-candidate-pass"),
        ("SKIP_PREREQUISITE", "accounting-skip-candidate-pass"),
        ("UNSUPPORTED", "accounting-unsupported-candidate-pass"),
    ):
        evaluate(
            control_name,
            lambda disposition=disposition: accounting_contradiction(disposition, (RoleResult("candidate", "pass"),)),
        )

    supervisor = Supervisor()
    python = sys.executable
    teardown_backend = _teardown_backend()
    supervisor_unavailable = ""
    try:
        budget_result = supervisor.run([python, "-c", "print('x' * 100)"], timeout=3, output_budget=10)
    except CgroupUnavailable as error:
        supervisor_unavailable = str(error)
        internal_failures.append(f"supervisor teardown backend {teardown_backend} is unavailable: {error}")
    else:
        if budget_result.output_truncated and len(budget_result.stdout) <= 10:
            checks.append("supervisor output byte budget bounds captured output")
        else:
            internal_failures.append("supervisor output byte budget positive check failed")
        if budget_result.teardown_backend != "unsupported" and budget_result.teardown_state == "verified-empty" and budget_result.outcome == "exit":
            checks.append("leaf target teardown is verified empty through " + budget_result.teardown_backend)
        elif budget_result.teardown_backend == "unsupported" and budget_result.teardown_state == "fork-tainted-unproven":
            checks.append("leaf target teardown is explicitly unproven without a strict backend")
        else:
            internal_failures.append(
                f"leaf target teardown check failed: outcome={budget_result.outcome} state={budget_result.teardown_state} backend={budget_result.teardown_backend}"
            )

    def guest_panic() -> tuple[bool, str]:
        result = supervisor.run([python, "-c", "print('kernel panic: injected control')"], timeout=3, output_budget=4096)
        return result.outcome == "panic", f"outcome={result.outcome}"

    evaluate("guest-panic", guest_panic)

    def bracket_panic() -> tuple[bool, str]:
        result = supervisor.run([python, "-c", "print('[PANIC]: setup failure')"], timeout=3, output_budget=4096)
        return result.outcome == "panic", f"outcome={result.outcome}"

    evaluate("guest-bracket-panic", bracket_panic)

    def non_resettable_panic() -> tuple[bool, str]:
        result = supervisor.run([python, "-c", "print('Non-resettable panic!')"], timeout=3, output_budget=4096)
        return result.outcome == "panic", f"outcome={result.outcome}"

    evaluate("guest-non-resettable-panic", non_resettable_panic)

    if not supervisor_unavailable:
        plain_panic_result = supervisor.run([python, "-c", "print('panic')"], timeout=3, output_budget=4096)
        if plain_panic_result.outcome == "exit":
            checks.append("generic panic substring does not trigger panic classification")
        else:
            internal_failures.append(f"generic panic substring misclassified as {plain_panic_result.outcome}")

    def panic_after_output_budget() -> tuple[bool, str]:
        code = "import sys; sys.stdout.write('x' * 2048); sys.stdout.write('kernel panic: after budget'); sys.stdout.flush()"
        result = supervisor.run([python, "-c", code], timeout=3, output_budget=16)
        return result.outcome == "panic" and result.output_truncated, f"outcome={result.outcome} truncated={result.output_truncated}"

    evaluate("panic-after-output-budget", panic_after_output_budget)

    def verbose_output_is_activity() -> tuple[bool, str]:
        code = (
            "import os, time; end = time.monotonic() + 1.5\n"
            "while time.monotonic() < end:\n"
            " os.write(1, b'x' * 100); time.sleep(0.005)"
        )
        result = supervisor.run([python, "-c", code], timeout=5, output_budget=16, silence_timeout=0.75)
        passed = result.outcome == "exit" and result.output_truncated and result.duration_seconds > 0.75
        return passed, f"outcome={result.outcome} bytes={result.stdout_bytes}"

    evaluate("verbose-output-not-silence", verbose_output_is_activity)

    def guest_hang() -> tuple[bool, str]:
        code = "import time; print('HANG-MARKER', flush=True); time.sleep(30)"

        def hook(stream: str, chunk: bytes) -> str | None:
            if b"HANG-MARKER" in chunk:
                return "hang"
            return None

        result = supervisor.run([python, "-c", code], timeout=5, output_budget=4096, event_hook=hook)
        return result.outcome == "hang", f"outcome={result.outcome}"

    evaluate("guest-hang", guest_hang)

    def host_timeout() -> tuple[bool, str]:
        result = supervisor.run([python, "-c", "import time; time.sleep(5)"], timeout=0.2, output_budget=4096)
        return result.outcome == "timeout", f"outcome={result.outcome}"

    evaluate("host-timeout", host_timeout)

    def timeout_cleanup_failure_escalates() -> tuple[bool, str]:
        def cleanup() -> None:
            raise RuntimeError("injected timeout cleanup failure")

        result = supervisor.run([python, "-c", "import time; time.sleep(5)"], timeout=0.2, output_budget=4096, cleanup=cleanup)
        detail = f"outcome={result.outcome} details={result.teardown_details}"
        return bool(result.cleanup_errors) and result.outcome == "harness-error", detail

    evaluate("timeout-cleanup-failure-escalates", timeout_cleanup_failure_escalates)

    def fork_panic_escalates() -> tuple[bool, str]:
        child = "import time; time.sleep(1)"
        code = f"import subprocess, sys; subprocess.Popen([sys.executable, '-c', {child!r}]); print('kernel panic: forked control', flush=True)"
        result = supervisor.run([python, "-c", code], timeout=5, output_budget=4096)
        detail = f"outcome={result.outcome} teardown={result.teardown_state} details={result.teardown_details}"
        return result.outcome == "harness-error" and result.teardown_state == "fork-tainted-unproven", detail

    if teardown_backend != LINUX_CGROUP_BACKEND:
        evaluate("fork-panic-escalates", fork_panic_escalates)

    def reader_capture_failure_escalates() -> tuple[bool, str]:
        code = "import os\nfor _ in range(200):\n os.write(1, b'x' * 1024)"
        with mock.patch.object(supervisor_module.select, "select", side_effect=ValueError("filedescriptor out of range in select()")):
            result = supervisor.run([python, "-c", code], timeout=0.4, output_budget=4096)
        detail = f"outcome={result.outcome} reader_errors={result.reader_errors} bytes={result.stdout_bytes}"
        return bool(result.reader_errors) and result.outcome == "harness-error", detail

    evaluate("reader-capture-failure-escalates", reader_capture_failure_escalates)

    def supervisor_nonfinite_timeouts() -> tuple[bool, str]:
        rejected = []
        for kwargs in ({"timeout": float("nan")}, {"timeout": float("inf")}, {"timeout": 1, "silence_timeout": float("nan")}, {"timeout": 1, "process_tree_interval": float("nan")}):
            try:
                supervisor.run([python, "-c", "pass"], output_budget=1024, **kwargs)
            except ValueError:
                rejected.append(True)
            else:
                rejected.append(False)
        return all(rejected), f"rejections={rejected}"

    evaluate("supervisor-nonfinite-timeouts", supervisor_nonfinite_timeouts)

    def orphaned_child() -> tuple[bool, str]:
        child = "import time; time.sleep(30)"
        code = f"import subprocess, sys; subprocess.Popen([sys.executable, '-c', {child!r}]); print('orphan parent exiting', flush=True)"
        result = supervisor.run([python, "-c", code], timeout=5, output_budget=4096)
        detected = (
            result.outcome == "harness-error"
            and result.teardown_state == "fork-tainted-unproven"
            and not result.observed_descendant_pids
        )
        return detected, f"outcome={result.outcome} teardown={result.teardown_state} observed={result.observed_descendant_pids}"

    if teardown_backend != LINUX_CGROUP_BACKEND:
        evaluate("orphaned-child", orphaned_child)

    def regrouped_grandchild() -> tuple[bool, str]:
        sync_path = bundle.work_dir / "fast-setsid-ready"
        grandchild = (
            f"import os, time; os.setsid(); open({str(sync_path)!r}, 'w').close(); "
            "devnull = os.open(os.devnull, os.O_WRONLY); os.dup2(devnull, 1); os.dup2(devnull, 2); time.sleep(30)"
        )
        child = (
            f"import subprocess, sys; process = subprocess.Popen([sys.executable, '-c', {grandchild!r}]); "
            "print('GRANDPID=%d' % process.pid, flush=True)"
        )
        code = (
            f"import os, subprocess, sys, time; subprocess.Popen([sys.executable, '-c', {child!r}]); "
            f"deadline = time.time() + 1.0\nwhile not os.path.exists({str(sync_path)!r}) and time.time() < deadline:\n time.sleep(0.005)"
        )
        result = supervisor.run([python, "-c", code], timeout=5, output_budget=4096)
        try:
            sync_path.unlink()
        except FileNotFoundError:
            pass
        marker = next((line for line in result.stdout.decode(errors="replace").splitlines() if line.startswith("GRANDPID=")), "")
        grandchild_pid = int(marker.split("=", 1)[1]) if marker else -1
        cleanup_error = ""
        survivor_was_alive = False
        if grandchild_pid > 0:
            try:
                os.kill(grandchild_pid, 0)
                survivor_was_alive = True
            except ProcessLookupError:
                pass
            try:
                os.kill(grandchild_pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            deadline = time.monotonic() + 0.5
            while time.monotonic() < deadline:
                try:
                    os.kill(grandchild_pid, 0)
                except ProcessLookupError:
                    break
                time.sleep(0.01)
            else:
                cleanup_error = "test-owned grandchild survived cleanup"
        detected = (
            grandchild_pid > 0
            and survivor_was_alive
            and result.outcome == "harness-error"
            and result.teardown_state in {"fork-tainted-unproven", "failed"}
            and not cleanup_error
        )
        detail = (
            f"outcome={result.outcome} teardown={result.teardown_state} grandchild={grandchild_pid} alive={survivor_was_alive} "
            f"observed={result.observed_descendant_pids} details={result.teardown_details} cleanup={cleanup_error or 'ok'}"
        )
        return detected, detail

    if teardown_backend != LINUX_CGROUP_BACKEND:
        evaluate("fast-double-fork-setsid-unproven", regrouped_grandchild)

    def fork_watcher_registration_failure() -> tuple[bool, str]:
        with mock.patch.object(supervisor_module.select, "kqueue", side_effect=OSError(errno.EPERM, "injected kqueue failure")):
            result = supervisor.run([python, "-c", "print('watcher registration control')"], timeout=3, output_budget=4096)
        detected = (
            result.outcome == "harness-error"
            and result.teardown_state == "fork-tainted-unproven"
            and any("process fork watcher registration failed" in item for item in result.teardown_details)
        )
        return detected, f"outcome={result.outcome} teardown={result.teardown_state} details={result.teardown_details}"

    def fork_watcher_read_failure() -> tuple[bool, str]:
        real_kqueue = supervisor_module.select.kqueue

        class FailingReadWatcher:
            def __init__(self) -> None:
                self.inner = real_kqueue()

            def control(self, changelist, maxevents, timeout):
                if changelist is None:
                    raise OSError(errno.EIO, "injected kevent read failure")
                return self.inner.control(changelist, maxevents, timeout)

            def close(self) -> None:
                self.inner.close()

        with mock.patch.object(supervisor_module.select, "kqueue", side_effect=FailingReadWatcher):
            result = supervisor.run([python, "-c", "print('watcher read control')"], timeout=3, output_budget=4096)
        detected = (
            result.outcome == "harness-error"
            and result.teardown_state == "fork-tainted-unproven"
            and any("process fork watcher read failed" in item for item in result.teardown_details)
        )
        return detected, f"outcome={result.outcome} teardown={result.teardown_state} details={result.teardown_details}"

    def process_scan_failure() -> tuple[bool, str]:
        with mock.patch.object(
            supervisor_module.ProcessTreeTracker,
            "update",
            side_effect=supervisor_module.ProcessTreeError("injected scan failure"),
        ):
            result = supervisor.run([python, "-c", "print('scan control')"], timeout=3, output_budget=4096)
        detected = (
            result.outcome == "harness-error"
            and result.teardown_state == "fork-tainted-unproven"
            and any("injected scan failure" in item for item in result.tree_errors)
            and any("process scan: injected scan failure" in item for item in result.teardown_details)
        )
        return detected, f"outcome={result.outcome} teardown={result.teardown_state} tree_errors={result.tree_errors}"

    if teardown_backend not in {LINUX_CGROUP_BACKEND, None}:
        evaluate("fork-watcher-registration-failure", fork_watcher_registration_failure)
        evaluate("fork-watcher-read-failure", fork_watcher_read_failure)
        evaluate("process-scan-failure", process_scan_failure)

    def descendant_program(
        label: str, detached_grandchild: bool, after_ready: str, prelude: str = "", hold: str = "time.sleep(30)"
    ) -> tuple[str, Path]:
        ready = bundle.work_dir / f"{label}-ready"
        descendant = (
            "import os, time\n"
            + ("os.setsid(); devnull = os.open(os.devnull, os.O_WRONLY); os.dup2(devnull, 1); os.dup2(devnull, 2)\n" if detached_grandchild else "")
            + prelude
            + "start = open('/proc/self/stat').read().rsplit(')', 1)[1].split()[19]\n"
            + f"open({str(ready) + '.tmp'!r}, 'w').write('%d %s' % (os.getpid(), start))\n"
            + f"os.rename({str(ready) + '.tmp'!r}, {str(ready)!r})\n"
            + hold
        )
        spawned = f"import subprocess, sys; subprocess.Popen([sys.executable, '-c', {descendant!r}])"
        if detached_grandchild:
            spawned = f"import subprocess, sys; subprocess.Popen([sys.executable, '-c', {spawned!r}])"
        code = (
            f"import os, time\n{spawned}\n"
            "deadline = time.monotonic() + 5\n"
            f"while not os.path.exists({str(ready)!r}) and time.monotonic() < deadline:\n time.sleep(0.005)\n"
            f"descendant = open({str(ready)!r}).read() if os.path.exists({str(ready)!r}) else 'not-ready'\n"
            "print(descendant, flush=True)\n"
            + after_ready
        )
        return code, ready

    def parse_descendant(text: str) -> tuple[int, str]:
        fields = text.split()
        if len(fields) < 2 or not fields[0].isdigit():
            return -1, ""
        return int(fields[0]), fields[1]

    def run_with_descendant(
        label: str, detached_grandchild: bool, after_ready: str, prelude: str = "", hold: str = "time.sleep(30)"
    ) -> tuple[supervisor_module.SupervisedResult, int, str]:
        code, ready = descendant_program(label, detached_grandchild, after_ready, prelude, hold)
        result = supervisor.run([python, "-c", code], timeout=10, output_budget=4096)
        ready.unlink(missing_ok=True)
        pid, start_ticks = parse_descendant(result.stdout.decode(errors="replace"))
        return result, pid, start_ticks

    def reap_if_alive(pid: int, start_ticks: str) -> bool:
        if pid <= 0 or not _linux_process_alive(pid, start_ticks):
            return False
        os.kill(pid, signal.SIGKILL)
        return True

    def leftover_run_cgroups() -> list[Path]:
        parent, _ = delegated_cgroup()
        return sorted(path for path in parent.iterdir() if path.is_dir() and path.name.startswith(f"qual-{os.getpid()}-"))

    def cgroup_orphaned_child_killed() -> tuple[bool, str]:
        result, pid, start_ticks = run_with_descendant("cgroup-orphaned-child", False, "")
        survived = reap_if_alive(pid, start_ticks)
        detected = (
            pid > 0 and not survived and pid in result.killed_descendant_pids
            and result.outcome == "exit" and result.teardown_state == "verified-empty"
        )
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} child={pid} survived={survived} "
            f"killed={result.killed_descendant_pids} details={result.teardown_details}"
        )

    def cgroup_setsid_grandchild_killed() -> tuple[bool, str]:
        result, pid, start_ticks = run_with_descendant("cgroup-setsid-grandchild", True, "")
        survived = reap_if_alive(pid, start_ticks)
        detected = (
            pid > 0 and not survived and pid in result.killed_descendant_pids
            and result.outcome == "exit" and result.teardown_state == "verified-empty"
        )
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} grandchild={pid} survived={survived} "
            f"killed={result.killed_descendant_pids} details={result.teardown_details}"
        )

    def cgroup_fork_panic_contained() -> tuple[bool, str]:
        result, pid, start_ticks = run_with_descendant("cgroup-fork-panic", True, "print('kernel panic: forked control', flush=True)")
        survived = reap_if_alive(pid, start_ticks)
        detected = (
            pid > 0 and not survived and pid in result.killed_descendant_pids
            and result.outcome == "panic" and result.teardown_state == "verified-empty"
        )
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} grandchild={pid} survived={survived} "
            f"killed={result.killed_descendant_pids}"
        )

    def cgroup_undelegated_fails_closed() -> tuple[bool, str]:
        marker = bundle.work_dir / "undelegated-target-ran"
        cause = ""
        with mock.patch.object(linux_cgroup_module.os, "access", return_value=False):
            try:
                supervisor.run([python, "-c", f"open({str(marker)!r}, 'w').close()"], timeout=3, output_budget=4096)
            except CgroupUnavailable as error:
                cause = str(error)
        ran = marker.exists()
        detected = "is not delegated" in cause and "cgroup.procs" in cause and not ran
        return detected, f"cause={cause or 'none'} target_ran={ran}"

    def cgroup_placement_failure_withholds_target() -> tuple[bool, str]:
        marker = bundle.work_dir / "unplaced-target-ran"
        with mock.patch.object(RunCgroup, "adopt", side_effect=CgroupError("injected placement failure")), \
                mock.patch.object(supervisor_module, "_stop_group"):
            result = supervisor.run([python, "-c", f"open({str(marker)!r}, 'w').close()"], timeout=3, output_budget=4096)
        ran = marker.exists()
        detected = (
            not ran and result.exit_code == 126 and result.outcome == "harness-error"
            and any("injected placement failure" in item for item in result.teardown_details)
        )
        return detected, (
            f"outcome={result.outcome} exit={result.exit_code} teardown={result.teardown_state} target_ran={ran} "
            f"details={result.teardown_details}"
        )

    def cgroup_teardown_failure_escalates() -> tuple[bool, str]:
        write = linux_cgroup_module._write

        def refuse_kill(path: Path, data: str) -> None:
            if path.name == "cgroup.kill":
                raise OSError(errno.EACCES, "injected cgroup.kill failure")
            write(path, data)

        with mock.patch.object(linux_cgroup_module, "_write", side_effect=refuse_kill), \
                mock.patch.object(RunCgroup, "teardown", partialmethod(RunCgroup.teardown, timeout=0.5)):
            result, pid, start_ticks = run_with_descendant("cgroup-teardown-failure", True, "")
        survived = reap_if_alive(pid, start_ticks)
        removal_errors: list[str] = []
        deadline = time.monotonic() + 3.0
        for path in leftover_run_cgroups():
            while True:
                try:
                    path.rmdir()
                    break
                except OSError as error:
                    if time.monotonic() >= deadline:
                        removal_errors.append(f"{path.name}: {error}")
                        break
                    time.sleep(0.01)
        detected = (
            survived and pid in result.observed_descendant_pids and not removal_errors
            and result.teardown_state == "failed" and result.outcome == "harness-error"
            and any("injected cgroup.kill failure" in item for item in result.teardown_details)
        )
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} grandchild={pid} survived={survived} "
            f"observed={result.observed_descendant_pids} details={result.teardown_details} removal={removal_errors or 'ok'}"
        )

    def cgroup_exception_teardown_kills_grandchild() -> tuple[bool, str]:
        code, ready = descendant_program("cgroup-exception", True, "time.sleep(30)")
        started: list[tuple[int, str]] = []

        def poll_guest() -> None:
            if ready.exists():
                started.append(parse_descendant(ready.read_text(encoding="ascii")))
                raise QemuError("injected guest poll failure")

        propagated = ""
        notes: list[str] = []
        try:
            supervisor.run([python, "-c", code], timeout=10, output_budget=4096, poll_guest=poll_guest)
        except QemuError as error:
            propagated = str(error)
            notes = list(getattr(error, "__notes__", []))
        ready.unlink(missing_ok=True)
        pid, start_ticks = started[0] if started else (-1, "")
        survived = reap_if_alive(pid, start_ticks)
        leftover = [path.name for path in leftover_run_cgroups()]
        detected = propagated == "injected guest poll failure" and pid > 0 and not survived and not leftover and not notes
        return detected, f"propagated={propagated!r} grandchild={pid} survived={survived} leftover={leftover} notes={notes}"

    def escape_to_harness_cgroup() -> str:
        parent, _ = delegated_cgroup()
        return f"os.write(os.open({str(parent / 'cgroup.procs')!r}, os.O_WRONLY), b'%d' % os.getpid())\n"

    def cgroup_escaped_group_member_fails(label: str, hold: str, after_ready: str, marker: str) -> tuple[bool, str]:
        result, pid, start_ticks = run_with_descendant(label, False, after_ready, escape_to_harness_cgroup(), hold)
        survived = reap_if_alive(pid, start_ticks)
        stdout = result.stdout.decode(errors="replace")
        outlived = [item for item in result.teardown_details if f"live members [{pid}] of process group" in item]
        detected = (
            pid > 0 and not survived and bool(outlived) and pid not in result.killed_descendant_pids
            and marker in stdout and result.teardown_state == "failed" and result.outcome == "harness-error"
        )
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} escapee={pid} survived={survived} "
            f"killed={result.killed_descendant_pids} marker={marker in stdout} details={result.teardown_details}"
        )

    def cgroup_escaped_member_fails() -> tuple[bool, str]:
        return cgroup_escaped_group_member_fails("cgroup-escaped-member", "time.sleep(30)", "", "")

    def cgroup_escaped_thread_group_fails() -> tuple[bool, str]:
        leader_exits = (
            "import ctypes, threading\n"
            "threading.Thread(target=time.sleep, args=(30,)).start()\n"
            "ctypes.CDLL(None).pthread_exit(None)"
        )
        leader_zombie = (
            "state = ''\n"
            "deadline = time.monotonic() + 5\n"
            "while state != 'Z' and time.monotonic() < deadline:\n"
            " state = open('/proc/%s/stat' % descendant.split()[0]).read().rsplit(')', 1)[1].split()[0]\n"
            " time.sleep(0.005)\n"
            "print('leader-state', state, flush=True)\n"
        )
        return cgroup_escaped_group_member_fails("cgroup-escaped-thread", leader_exits, leader_zombie, "leader-state Z")

    def cgroup_fork_hop_member_killed() -> tuple[bool, str]:
        heartbeat = bundle.work_dir / "cgroup-fork-hop-heartbeat"
        heartbeat.unlink(missing_ok=True)
        detach_output = "devnull = os.open(os.devnull, os.O_WRONLY); os.dup2(devnull, 1); os.dup2(devnull, 2)\n"
        hop = (
            f"beat = os.open({str(heartbeat)!r}, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)\n"
            "end = time.monotonic() + 10\n"
            "while time.monotonic() < end:\n"
            " if os.fork() != 0:\n"
            "  os._exit(0)\n"
            " os.write(beat, b'.')\n"
            " time.sleep(0.002)\n"
        )
        hopping = (
            "deadline = time.monotonic() + 5\n"
            f"while (not os.path.exists({str(heartbeat)!r}) or os.path.getsize({str(heartbeat)!r}) < 20) and time.monotonic() < deadline:\n"
            " time.sleep(0.005)\n"
            f"print('hops', os.path.getsize({str(heartbeat)!r}) if os.path.exists({str(heartbeat)!r}) else 0, 'pgid', os.getpgrp(), flush=True)\n"
        )
        result, _, _ = run_with_descendant("cgroup-fork-hop", False, hopping, escape_to_harness_cgroup() + detach_output, hop)
        fields = result.stdout.decode(errors="replace").split()
        hops = int(fields[fields.index("hops") + 1]) if "hops" in fields[:-1] else 0
        pgid = int(fields[fields.index("pgid") + 1]) if "pgid" in fields[:-1] else -1
        before = heartbeat.stat().st_size if heartbeat.exists() else 0
        time.sleep(0.3)
        after = heartbeat.stat().st_size if heartbeat.exists() else 0
        if after != before and pgid > 0:
            os.killpg(pgid, signal.SIGKILL)
        heartbeat.unlink(missing_ok=True)
        detected = hops >= 20 and after == before
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} hops_at_root_exit={hops} "
            f"heartbeat_after_run={before}->{after} details={result.teardown_details}"
        )

    def cgroup_unsignalable_group_fails() -> tuple[bool, str]:
        killpg = os.killpg

        def refuse_probe(pgid: int, sig: int) -> None:
            if sig == 0:
                raise PermissionError(errno.EPERM, "injected killpg permission failure")
            killpg(pgid, sig)

        with mock.patch.object(supervisor_module, "live_process_group_members", return_value=[]), \
                mock.patch.object(supervisor_module.os, "killpg", side_effect=refuse_probe):
            result = supervisor.run([python, "-c", "print('unsignalable group control')"], timeout=3, output_budget=4096)
        detected = (
            result.teardown_state == "failed" and result.outcome == "harness-error"
            and any("cannot see or signal" in item for item in result.teardown_details)
        )
        return detected, f"outcome={result.outcome} teardown={result.teardown_state} details={result.teardown_details}"

    def cgroup_zombie_group_member_verified() -> tuple[bool, str]:
        code = (
            "import os, time\n"
            "child = os.fork()\n"
            "if child == 0:\n os._exit(0)\n"
            "state = ''\n"
            "deadline = time.monotonic() + 5\n"
            "while state != 'Z' and time.monotonic() < deadline:\n"
            " state = open('/proc/%d/stat' % child).read().rsplit(')', 1)[1].split()[0]\n"
            " time.sleep(0.005)\n"
            "print(child, state, flush=True)\n"
        )
        _set_child_subreaper(True)
        try:
            result = supervisor.run([python, "-c", code], timeout=10, output_budget=4096)
        finally:
            _set_child_subreaper(False)
        fields = result.stdout.decode(errors="replace").split()
        zombie = int(fields[0]) if fields and fields[0].isdigit() else -1
        held = False
        if zombie > 0:
            try:
                held = os.waitpid(zombie, os.WNOHANG)[0] == zombie
            except ChildProcessError:
                held = False
        detected = held and fields[1:2] == ["Z"] and result.outcome == "exit" and result.teardown_state == "verified-empty"
        return detected, (
            f"outcome={result.outcome} teardown={result.teardown_state} zombie={zombie} state={fields[1:2]} "
            f"held_until_reaped={held} details={result.teardown_details}"
        )

    if teardown_backend == LINUX_CGROUP_BACKEND:
        evaluate("cgroup-orphaned-child-killed", cgroup_orphaned_child_killed)
        evaluate("cgroup-setsid-grandchild-killed", cgroup_setsid_grandchild_killed)
        evaluate("cgroup-fork-panic-contained", cgroup_fork_panic_contained)
        evaluate("cgroup-undelegated-fails-closed", cgroup_undelegated_fails_closed)
        evaluate("cgroup-placement-failure-withholds-target", cgroup_placement_failure_withholds_target)
        evaluate("cgroup-teardown-failure-escalates", cgroup_teardown_failure_escalates)
        evaluate("cgroup-exception-teardown-kills-grandchild", cgroup_exception_teardown_kills_grandchild)
        evaluate("cgroup-escaped-group-member-fails", cgroup_escaped_member_fails)
        evaluate("cgroup-escaped-thread-group-fails", cgroup_escaped_thread_group_fails)
        evaluate("cgroup-zombie-group-member-verified", cgroup_zombie_group_member_verified)
        evaluate("cgroup-fork-hop-member-killed", cgroup_fork_hop_member_killed)
        evaluate("cgroup-unsignalable-group-fails", cgroup_unsignalable_group_fails)

    positive_rc, positive_stdout = _wrapper_probe(_EXEC_RELEASE_BYTE)
    if positive_rc == 0 and b"target-execed" in positive_stdout:
        checks.append("exec gate authorizes the target only with the release byte")
    else:
        internal_failures.append(f"exec gate positive probe failed: rc={positive_rc} stdout={positive_stdout[:80]!r}")

    def exec_gate_eof() -> tuple[bool, str]:
        returncode, stdout = _wrapper_probe(None)
        detected = b"target-execed" not in stdout and returncode != 0
        return detected, f"rc={returncode} execed={b'target-execed' in stdout}"

    evaluate("exec-gate-eof", exec_gate_eof)

    def exec_gate_wrong_byte() -> tuple[bool, str]:
        wrong_byte = bytes([_EXEC_RELEASE_BYTE[0] ^ 0xFF])
        returncode, stdout = _wrapper_probe(wrong_byte)
        detected = b"target-execed" not in stdout and returncode != 0
        return detected, f"rc={returncode} execed={b'target-execed' in stdout}"

    evaluate("exec-gate-wrong-byte", exec_gate_wrong_byte)

    def setup_exception_kills_child() -> tuple[bool, str]:
        token = "lc02-setup-exception-" + uuid.uuid4().hex
        code = f"import time; print('{token}', flush=True); time.sleep(30)"
        propagated = ""
        if teardown_backend == LINUX_CGROUP_BACKEND:
            injection = mock.patch.object(RunCgroup, "adopt", side_effect=RuntimeError("injected setup failure"))
        else:
            injection = mock.patch.object(supervisor_module, "ProcessTreeTracker", side_effect=RuntimeError("injected setup failure"))
        try:
            with injection:
                supervisor.run([python, "-c", code], timeout=5, output_budget=4096)
        except RuntimeError as error:
            propagated = str(error)
        if propagated != "injected setup failure":
            return False, f"injected post-spawn setup exception did not propagate: {propagated or 'nothing raised'}"
        survivors: list[int] = []
        deadline = time.monotonic() + 3.0
        while time.monotonic() < deadline:
            survivors = _scan_token_pids(token)
            if not survivors:
                break
            time.sleep(0.05)
        for pid in survivors:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        detected = not survivors
        return detected, f"propagated={propagated!r} survivors={survivors}"

    evaluate("setup-exception-kills-child", setup_exception_kills_child)

    def interrupted_cleanup() -> tuple[bool, str]:
        def cleanup() -> None:
            raise RuntimeError("injected cleanup interruption")

        result = supervisor.run([python, "-c", "print('cleanup control')"], timeout=3, output_budget=4096, cleanup=cleanup)
        detected = bool(result.cleanup_errors) and result.outcome == "harness-error"
        detail = "; ".join(result.cleanup_errors) + f" outcome={result.outcome}" if result.cleanup_errors else f"no cleanup error outcome={result.outcome}"
        return detected, detail

    evaluate("interrupted-cleanup", interrupted_cleanup)

    def full_output_disk() -> tuple[bool, str]:
        class FullDisk:
            def write(self, data: bytes) -> int:
                raise OSError(errno.ENOSPC, "No space left on device")

            def flush(self) -> None:
                return None

            def close(self) -> None:
                return None

        result = supervisor.run(
            [python, "-c", "print('full disk control')"],
            timeout=3,
            output_budget=4096,
            log_opener=lambda: FullDisk(),
        )
        detected = is_full_disk_error(result.log_errors) and result.outcome == "harness-error"
        detail = (_render_os_errors(result.log_errors) or "no log error") + f" outcome={result.outcome}"
        return detected, detail

    evaluate("full-output-disk", full_output_disk)

    def logging_failure() -> tuple[bool, str]:
        missing_parent = bundle.work_dir / "missing-log-parent" / "supervisor.log"
        result = supervisor.run(
            [python, "-c", "print('logging control')"],
            timeout=3,
            output_budget=4096,
            log_path=missing_parent,
        )
        detected = bool(result.log_errors) and not is_full_disk_error(result.log_errors) and result.outcome == "harness-error"
        detail = (_render_os_errors(result.log_errors) or "no log error") + f" outcome={result.outcome}"
        return detected, detail

    evaluate("logging-failure", logging_failure)

    if teardown_backend == LINUX_CGROUP_BACKEND and not supervisor_unavailable:
        try:
            parent, _ = delegated_cgroup()
            leaked = sorted(path.name for path in parent.iterdir() if path.is_dir() and path.name.startswith(f"qual-{os.getpid()}-"))
        except (CgroupUnavailable, OSError) as error:
            internal_failures.append(f"run cgroup leak check failed: {error}")
        else:
            if leaked:
                internal_failures.append(f"run cgroups outlived their supervised runs: {leaked}")
            else:
                checks.append("every run cgroup was removed after its supervised run")

    def missing_artifact() -> tuple[bool, str]:
        control_bundle = EvidenceBundle.create(qualification_root)
        try:
            control_bundle.register_artifact("missing.bin", b"missing artifact control")
            path = control_bundle.root / control_bundle.registry["missing.bin"]["path"]
            path.unlink()
            diagnostics = control_bundle.validate_artifacts()
            return any(item.category == "missing-artifact" for item in diagnostics), "; ".join(item.render() for item in diagnostics) or "no diagnostics"
        finally:
            shutil.rmtree(control_bundle.root)

    evaluate("missing-artifact", missing_artifact)

    def checksum_mismatch() -> tuple[bool, str]:
        control_bundle = EvidenceBundle.create(qualification_root)
        try:
            control_bundle.register_artifact("corrupt.bin", b"original bytes")
            path = control_bundle.root / control_bundle.registry["corrupt.bin"]["path"]
            path.write_bytes(b"corrupted bytes")
            diagnostics = control_bundle.validate_artifacts()
            return any(item.category == "checksum-mismatch" for item in diagnostics), "; ".join(item.render() for item in diagnostics) or "no diagnostics"
        finally:
            shutil.rmtree(control_bundle.root)

    evaluate("checksum-mismatch", checksum_mismatch)

    def source_hash_input_sensitivity() -> tuple[bool, str]:
        fixture = bundle.work_dir / "source-hash-inputs"
        vendor = fixture / "vendor" / "smoltcp" / "src"
        vendor.mkdir(parents=True, exist_ok=True)
        (fixture / "kernel").mkdir(parents=True, exist_ok=True)
        (fixture / ".cargo").mkdir(parents=True, exist_ok=True)
        (fixture / "Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        (fixture / "kernel" / "lib.rs").write_text("pub fn kernel() {}\n", encoding="utf-8")
        baseline = asterinas_source_tree_hash(fixture)
        (vendor / "lib.rs").write_text("pub fn changed() {}\n", encoding="utf-8")
        with_vendor = asterinas_source_tree_hash(fixture)
        (fixture / ".cargo" / "config.toml").write_text("[source.crates-io]\nreplace-with = \"mirror\"\n", encoding="utf-8")
        with_cargo = asterinas_source_tree_hash(fixture)
        detected = baseline != with_vendor and with_vendor != with_cargo
        detail = f"base={baseline[:12]} vendor={with_vendor[:12]} cargo={with_cargo[:12]}"
        return detected, detail

    evaluate("source-hash-vendored-and-cargo-sensitivity", source_hash_input_sensitivity)

    def source_hash_ignores_generated_outputs() -> tuple[bool, str]:
        fixture = bundle.work_dir / "source-hash-generated-outputs"
        fixture.mkdir()
        baseline = asterinas_source_tree_hash(fixture)
        for name in (
            ".git",
            "test/qualification/qualcore/__pycache__/lock.cpython-313.pyc",
            "test/qualification/linux/bzImage",
            "test/initramfs/build/ext2.img",
            "kernel/libs/short-vis-path/tests/syntax-and-behavior/Cargo.lock",
        ):
            path = fixture / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"checkout-local output")
            if asterinas_source_tree_hash(fixture) != baseline:
                return False, f"{name} changed the source digest"
        return True, "checkout metadata and generated test outputs leave the source digest unchanged"

    evaluate("source-hash-generated-outputs", source_hash_ignores_generated_outputs)

    def probe_cache_container_identity() -> tuple[bool, str]:
        path = bundle.work_dir / "probe-cache-binary"
        path.write_bytes(b"cached probe")
        previous = {
            "probe": {
                "source_sha256": lock_module._sha256_file(repo / "test/qualification/probe/probe.c"),
                "modules": lock_module._probe_modules(repo),
                "nix_sha256": lock_module._sha256_file(repo / "test/qualification/probe/default.nix"),
                "binary_sha256": lock_module._sha256_file(path),
            },
            "asterinas_build": {
                "flake_lock_sha256": lock_module._sha256_file(repo / "flake.lock"),
                "nixpkgs_sha256": lock_module._sha256_file(repo / "distro/nixpkgs.nix"),
                "rust_toolchain_sha256": lock_module._sha256_file(repo / "rust-toolchain.toml"),
            },
            "dev_container": {"digest": "old-container"},
        }
        with mock.patch.object(lock_module, "read_json_file", return_value=previous):
            stale = _probe_rebuild_required(repo, path, "new-container")
        matching = copy.deepcopy(previous)
        matching["dev_container"]["digest"] = "new-container"
        with mock.patch.object(lock_module, "read_json_file", return_value=matching):
            fresh = _probe_rebuild_required(repo, path, "new-container")
        return stale and not fresh, f"stale container rebuild={stale} matching container rebuild={fresh}"

    evaluate("probe-cache-container-identity", probe_cache_container_identity)

    valid_log = bundle.work_dir / "blklog-valid.log"
    _blklog_fixture(valid_log, [(0, 1, 0), (0, 0, LOG_FLUSH_FLAG)])
    valid_failures = validate_blklogwrites(valid_log)
    if not valid_failures:
        checks.append("complete blklogwrites log with a flush record is accepted")
    else:
        internal_failures.append("valid blklogwrites fixture was rejected: " + "; ".join(valid_failures))

    def backend_write_policy() -> tuple[bool, str]:
        payload = {"expect_writes_by_backend": {"linux": True, "asterinas": False}}
        linux = validate_blklogwrites(valid_log, expect_writes=expected_storage_writes(payload, "linux"))
        candidate = validate_blklogwrites(valid_log, expect_writes=expected_storage_writes(payload, "asterinas"))
        empty = bundle.work_dir / "backend-empty.log"
        initialize_blklogwrites(empty)
        linux_empty = validate_blklogwrites(empty, expect_writes=expected_storage_writes(payload, "linux"))
        candidate_empty = validate_blklogwrites(empty, expect_writes=expected_storage_writes(payload, "asterinas"))
        return not linux and bool(candidate) and bool(linux_empty) and not candidate_empty, f"linux={linux} candidate={candidate} linux_empty={linux_empty} candidate_empty={candidate_empty}"

    evaluate("blklog-per-backend-write-policy", backend_write_policy)

    def incomplete_backend_write_policy() -> tuple[bool, str]:
        try:
            expected_storage_writes({"expect_writes_by_backend": {"linux": True}}, "linux")
        except RunFailure as error:
            return True, str(error)
        return False, "incomplete backend write policy was accepted"

    evaluate("blklog-incomplete-backend-write-policy", incomplete_backend_write_policy)

    def blklog_control(name, entries, cut=None, declared=None, want_fail=True):
        def function() -> tuple[bool, str]:
            path = bundle.work_dir / f"blklog-{name}.log"
            _blklog_fixture(path, entries, declared=declared)
            if cut is not None:
                raw = path.read_bytes()
                path.write_bytes(raw[:cut])
            failures = validate_blklogwrites(path)
            return (bool(failures) == want_fail), ("; ".join(failures) if failures else "log was accepted")
        return function

    def read_only_log_control(
        name: str, entries: list[tuple[int, int, int]], expected_error: str | None = None,
        *, corrupt: bool = False, missing: bool = False,
    ) -> tuple[bool, str]:
        path = bundle.work_dir / f"read-only-{name}.log"
        if corrupt:
            path.write_bytes(b"corrupt")
        elif entries:
            _blklog_fixture(path, entries)
        elif not missing:
            initialize_blklogwrites(path)
        failures = validate_blklogwrites(path, expect_writes=False)
        detected = not failures if expected_error is None else any(expected_error in item for item in failures)
        return detected, "; ".join(failures) or "valid empty storage log"

    evaluate("blklog-read-only-empty", lambda: read_only_log_control("empty", []))
    evaluate("blklog-read-only-flush", lambda: read_only_log_control("flush", [(0, 0, LOG_FLUSH_FLAG)]))
    evaluate("blklog-read-only-corrupt", lambda: read_only_log_control("corrupt", [], "truncated", corrupt=True))
    evaluate("blklog-read-only-missing", lambda: read_only_log_control("missing", [], "missing", missing=True))
    evaluate("blklog-read-only-write", lambda: read_only_log_control("write", [(0, 1, 0)], "unexpected"))
    evaluate("blklog-read-only-discard", lambda: read_only_log_control("discard", [(0, 1, LOG_DISCARD_FLAG)], "unexpected"))
    evaluate("blklog-read-only-unsupported-mark", lambda: read_only_log_control("mark", [(42, 1, LOG_MARK_FLAG)], "unsupported mark"))
    evaluate("blklog-read-only-invalid-flush", lambda: read_only_log_control("invalid-flush", [(42, 1, LOG_FLUSH_FLAG)], "invalid flush"))

    two_writes = [(0, 1, 0), (8, 1, 0)]
    evaluate("blklog-truncated-final-header-fields", blklog_control("final-header-fields", two_writes, cut=1552))
    evaluate("blklog-truncated-final-header-padding", blklog_control("final-header-padding", two_writes, cut=1576))
    evaluate("blklog-truncated-final-payload", blklog_control("final-payload", two_writes, cut=2304))
    evaluate("blklog-inconsistent-count", blklog_control("inconsistent-count", two_writes, declared=3))
    evaluate("blklog-impossible-size", blklog_control("impossible-size", [(0, 1 << 62, 0)]))
    evaluate("blklog-unsupported-flags", blklog_control("unsupported-flags", [(0, 1, 1 << 20)]))
    evaluate("blklog-no-data-writes", blklog_control("no-data-writes", [(0, 0, LOG_FLUSH_FLAG)]))

    def persistence_model(name: str, entries: list[tuple[int, int, int]]) -> tuple[bool, str]:
        path = bundle.work_dir / f"persistence-{name}.log"
        _blklog_fixture(path, entries)
        records = parse_records(path)
        cuts = enumerate_crash_cuts(records)
        detected = omitted_sync_detected(records)
        durable_at_last_cut = len(durable_writes(records, cuts[-1]))
        write_count = sum(1 for record in records if is_data_write(record))
        return cuts[0] == 0 and cuts[-1] == len(records) and durable_at_last_cut == write_count and not detected, (
            f"cuts={cuts} durable={durable_at_last_cut} writes={write_count} omitted={detected}"
        )

    evaluate(
        "persistence-synced-write-durable",
        lambda: persistence_model("synced", [(0, 1, 0), (8, 1, 0), (16, 0, LOG_FLUSH_FLAG)]),
    )

    def persistence_omitted() -> tuple[bool, str]:
        path = bundle.work_dir / "persistence-omitted.log"
        _blklog_fixture(path, [(0, 1, 0), (8, 0, LOG_FLUSH_FLAG), (16, 1, 0)])
        records = parse_records(path)
        detected = omitted_sync_detected(records)
        cuts = enumerate_crash_cuts(records)
        durable = durable_writes(records, cuts[-1])
        return detected and cuts == [0, 2] and len(durable) == 1 and durable[0].index == 0, (
            f"cuts={cuts} omitted={detected} durable={list(durable)}"
        )

    evaluate("persistence-omitted-sync-detected", persistence_omitted)

    def persistence_corrupt() -> tuple[bool, str]:
        path = bundle.work_dir / "persistence-corrupt.log"
        _blklog_fixture(path, [(0, 1, 0)])
        raw = path.read_bytes()
        path.write_bytes(raw[:800])
        try:
            parse_records(path)
        except ValueError:
            return True, "corrupt log rejected by model"
        return False, "corrupt log accepted by model"

    evaluate("persistence-corrupt-log-rejected", persistence_corrupt)

    def persistence_reconstructs_bytes() -> tuple[bool, str]:
        seed = bundle.work_dir / "persistence-seed.img"
        seed.write_bytes(b"\0" * 2048)
        log = bundle.work_dir / "persistence-reconstruct.log"
        _blklog_fixture(log, [(0, 2, 0), (0, 1, 0), (0, 0, LOG_FLUSH_FLAG), (1, 2, 0)])
        raw = bytearray(log.read_bytes())
        raw[512 * 5:512 * 6] = b"P" * 512
        log.write_bytes(raw)
        crash = bundle.work_dir / "persistence-recovered.img"
        cut = reconstruct_after_flush(seed, log, crash)
        expected = b"P" * 512 + b"\xAB" * 512 + b"\0" * 1024
        return cut == 3 and crash.read_bytes() == expected, f"cut={cut}, checked overwrite and volatile tail"

    evaluate("persistence-reconstructs-durable-bytes", persistence_reconstructs_bytes)

    def reconstruct_cut_control() -> tuple[bool, str]:
        seed = bundle.work_dir / "cut-seed.img"
        seed.write_bytes(b"S" * 1024)
        log = _blklog_fixture(
            bundle.work_dir / "cut-source.log", [(0, 1, 0), (0, 0, LOG_FLUSH_FLAG), (1, 1, 0)],
        )
        initial = bundle.work_dir / "cut-zero.img"
        reconstruct_cut(seed, log, initial, 0)
        flushed = bundle.work_dir / "cut-flushed.img"
        reconstruct_cut(seed, log, flushed, 2)
        if initial.read_bytes() != seed.read_bytes() or flushed.read_bytes() != b"\xAB" * 512 + b"S" * 512:
            return False, "zero and flush cuts reconstructed the wrong bytes"
        invalid = bundle.work_dir / "cut-non-flush.img"
        try:
            reconstruct_cut(seed, log, invalid, 1)
        except ValueError as error:
            return not invalid.exists(), str(error)
        return False, "non-flush cut was accepted"

    evaluate("reconstruct-cut-flush-boundaries", reconstruct_cut_control)

    def reconstruct_torn_cut_control() -> tuple[bool, str]:
        seed = bundle.work_dir / "torn-seed.img"
        seed.write_bytes(b"S" * 2560)
        log = _blklog_fixture(bundle.work_dir / "torn-source.log", [
            (0, 1, 0), (0, 0, LOG_FLUSH_FLAG), (1, 2, 0), (0, 0, LOG_FLUSH_FLAG),
            (0, 5, 0), (0, 0, LOG_FLUSH_FLAG),
        ])
        images = []
        for index, torn in enumerate(torn_cuts(log, 2)):
            output = bundle.work_dir / f"torn-{index}.img"
            reconstruct_cut(seed, log, output, 2, torn)
            images.append(output.read_bytes())
        new, old = b"\xAB" * 512, b"S" * 512
        sampled = torn_cuts(log, 4)
        ok = (
            torn_cuts(log, 0) == []
            and images == [new * 2 + old * 3, new + old + new + old * 2]
            and sampled == [(0,), (4,), (0, 1, 2, 3), (1, 2, 3, 4), (0, 1), (2, 3, 4), (0, 2, 4), (1, 3)]
        )
        return ok, f"two sectors give {len(images)} torn images, five give {sampled}"

    evaluate("reconstruct-torn-sector-subsets", reconstruct_torn_cut_control)

    def copied_input_control(name: str, original: bytes, replacement: bytes) -> tuple[bool, str]:
        path = bundle.work_dir / f"copy-{name}"
        path.write_bytes(original)
        expected = {name: sha256_bytes(original)}
        path.write_bytes(replacement)
        failures = verify_copied_input_hashes({name: path}, expected)
        return bool(failures) and "hash drift" in failures[0], "; ".join(failures) or "substituted bytes were accepted"

    for control_name in ("asterinas-kernel", "probe", "initramfs.cpio", "inputs.lock.json"):
        evaluate(
            f"snapshot-changed-{control_name}",
            lambda control_name=control_name: copied_input_control(control_name, b"verified bytes", b"substituted bytes"),
        )

    matching = bundle.work_dir / "copy-matching"
    matching.write_bytes(b"verified bytes")
    if not verify_copied_input_hashes({"probe": matching}, {"probe": sha256_bytes(b"verified bytes")}):
        checks.append("copied input identity matches the verified snapshot")
    else:
        internal_failures.append("matching copied input was rejected")

    def dummy_snapshot(**overrides) -> RunSnapshot:
        values = {
            "policy_hash": "0" * 64,
            "qemu_path": Path(sys.executable),
            "qemu_resolved_path": Path(sys.executable),
            "qemu_version": "control-version",
            "qemu_sha256": sha256_bytes(b"verified backend"),
            "manifest_hash": selection.manifest_hash,
            "payload_hash": selection.payload_hash,
            "case_ids": tuple(selection.case_ids),
            "expected_hashes": {},
            "initramfs_path": Path("initramfs.cpio"),
        }
        values.update(overrides)
        return RunSnapshot(**values)

    def selection_drift_control(field: str, value) -> tuple[bool, str]:
        try:
            assert_selection_snapshot(selection, dummy_snapshot(**{field: value}))
        except RunFailure as error:
            return True, str(error)
        return False, f"selection {field} drift was accepted"

    evaluate("snapshot-changed-selection-manifest", lambda: selection_drift_control("manifest_hash", "0" * 64))
    evaluate("snapshot-changed-selection-payload", lambda: selection_drift_control("payload_hash", "0" * 64))
    evaluate("snapshot-changed-selection-cases", lambda: selection_drift_control("case_ids", ("core.unknown",)))

    def snapshot_policy_control(change: str) -> tuple[bool, str]:
        backend = bundle.work_dir / f"verified-backend-{change}"
        backend.write_bytes(b"verified backend")
        policy = json.loads((repo / lock_module.LOCK_PATH).read_bytes())
        policy["qemu"] = {
            "path": str(backend),
            "resolved_path": str(backend.resolve()),
            "version": "control-version",
            "sha256": sha256_bytes(backend.read_bytes()),
        }
        verification = lock_module.LockVerification("0" * 64, (), {}, policy)
        replacement = selection
        if change == "backend":
            backend.write_bytes(b"substituted backend")
        else:
            replacement = Selection(
                selection.profile_name, selection.cases, "f" * 64,
                selection.payload_hash, selection.excluded,
            )
        with mock.patch("qualcore.runner.qemu_version", return_value="control-version"):
            try:
                create_snapshot(verification, replacement)
            except RunFailure as error:
                return True, str(error)
        return False, "snapshot accepted a substitution after verification"

    evaluate("snapshot-rejects-substituted-backend", lambda: snapshot_policy_control("backend"))
    evaluate("snapshot-rejects-substituted-selection", lambda: snapshot_policy_control("selection"))

    def policy_file_substitution() -> tuple[bool, str]:
        policy_repo = bundle.work_dir / "policy-repo"
        policy = policy_repo / lock_module.LOCK_PATH
        policy.parent.mkdir(parents=True)
        policy.write_text('{"schema": 1, "revision": "verified"}', encoding="utf-8")

        def replace_policy(*args) -> tuple[str, ...]:
            policy.write_text('{"schema": 1, "revision": "substituted"}', encoding="utf-8")
            return ()

        with mock.patch.object(lock_module, "verify_lock_document", side_effect=replace_policy):
            try:
                lock_module.verify_lock(policy_repo)
            except lock_module.LockError as error:
                return "changed during verification" in str(error), str(error)
        return False, "substituted policy was accepted"

    evaluate("snapshot-rejects-substituted-policy", policy_file_substitution)

    backend_path = bundle.work_dir / "backend-binary"
    backend_path.write_bytes(b"verified backend")
    backend_failures = verify_backend_identity(backend_path, sha256_bytes(b"other backend"), None)
    evaluate(
        "snapshot-changed-backend",
        lambda: (bool(backend_failures) and "hash drift" in backend_failures[0], "; ".join(backend_failures) or "backend substitution was accepted"),
    )

    evidence_case = selection.cases[0]
    valid_observed = _observed_values(
        ingest_result_stream(_stream(run_id, nonce, valid_records), _context(selection, run_id, nonce)),
        evidence_case.case_id,
    )

    def backend_fixture(**overrides) -> BackendEvidence:
        values = {
            "label": "control",
            "stream_run_id": "control-run",
            "nonce": "control-nonce",
            "execution_outcome": "exit",
            "exit_code": 0,
            "teardown_state": "verified-empty",
            "teardown_backend": LINUX_CGROUP_BACKEND,
            "killed_descendant_pids": (),
            "duration_seconds": 0.1,
            "ingestion_diagnostics": (),
            "observed": {evidence_case.case_id: valid_observed},
            "final_status": "pass",
            "stream_text": "",
            "console_text": "",
            "storage_diagnostics": (),
        }
        values.update(overrides)
        return BackendEvidence(**values)

    reference_fixture = backend_fixture()

    def crash_cut_case_control(fail_candidate: bool, torn_sectors: bool = False) -> tuple[bool, str]:
        qualification = repo / "test/qualification"
        cases = load_case_index([qualification / "contracts/xfs/journal.json"])
        journal = load_profile("xfs-journal", qualification / "profiles", cases)
        recovery = journal.case_map["xfs.journal-chmod-recover"]
        recovery = replace(
            recovery,
            case_id=f"{recovery.case_id}-{fail_candidate}-{torn_sectors}",
            payload={**recovery.payload, "crash_cut_flushes": {"at_least": 1, "at_most": 2}, "torn_sectors": torn_sectors},
        )
        fixture = bundle.work_dir / f"crash-case-{fail_candidate}-{torn_sectors}"
        fixture.mkdir()
        seed = fixture / "seed.img"
        seed.write_bytes(b"S" * 1536)
        log = _blklog_fixture(fixture / "write.log", [
            (0, 1, 0), (0, 0, LOG_FLUSH_FLAG),
            (1, 1, 0), (0, 0, LOG_FLUSH_FLAG),
            (2, 1, 0), (0, 0, LOG_FLUSH_FLAG),
        ])
        label = f"producer-{fail_candidate}-{torn_sectors}"
        bundle.register_file(f"{label}/blklogwrites.log", log)
        execution = []
        observations = {
            subtest.subtest_id: {item.assertion_id: item.expected for item in subtest.assertions}
            for subtest in recovery.expected_subtests
        }

        def execute(label: str, backend: str, image: tuple[Path, str]) -> BackendEvidence:
            path, digest = image
            content = path.read_bytes()
            execution.append((backend, content))
            if digest != sha256_bytes(content):
                raise ValueError("reconstructed image digest is wrong")
            values = copy.deepcopy(observations)
            if fail_candidate and label.endswith("cut4") and backend == "asterinas":
                values["mode"]["value"] = 0o100644
            return backend_fixture(label=label, observed={recovery.case_id: values})

        outcome, evidence = run_crash_cut_case(
            bundle, journal, {"xfs-clean.xfs": seed}, recovery, backend_fixture(label=label),
            "asterinas", execute,
        )
        if torn_sectors:
            return outcome.disposition == "FAIL" and not execution, outcome.reason
        expected_images = [b"\xAB" * 512 + b"S" * 1024, b"\xAB" * 1024 + b"S" * 512]
        expected_execution = [(backend, image) for image in expected_images for backend in ("linux", "asterinas")]
        matches = (
            execution == expected_execution
            and set(evidence) == {f"{recovery.case_id}@cut2", f"{recovery.case_id}@cut4"}
            and outcome.disposition == ("FAIL" if fail_candidate else "PASS")
            and (not fail_candidate or outcome.reason.startswith("cut4:"))
            and len(list(bundle.work_dir.glob(f"crash-*{fail_candidate}-{torn_sectors}*.img"))) == (1 if fail_candidate else 0)
        )
        return matches, outcome.reason

    evaluate("crash-cut-case-selects-flush-range", lambda: crash_cut_case_control(False))
    evaluate("crash-cut-case-rejects-wrong-recovered-mode", lambda: crash_cut_case_control(True))
    evaluate("crash-cut-case-rejects-missing-torn-states", lambda: crash_cut_case_control(False, torn_sectors=True))

    def persistence_cut_control(overrides: dict, expected_failure: str | None = None) -> tuple[bool, str]:
        fields = {"execution_outcome": "power-cut", "exit_code": -signal.SIGKILL}
        fields.update(overrides)
        failures = persistence_cut_failures(backend_fixture(**fields), "control", "control", evidence_case)
        ok = not failures if expected_failure is None else any(expected_failure in failure for failure in failures)
        return ok, "; ".join(failures) or "authenticated cut accepted"

    for name, overrides, expected_failure in (
        ("valid", {"stream_run_id": "control-control"}, None),
        ("wrong-run", {"stream_run_id": "unexpected"}, "another run"),
        ("wrong-nonce", {"stream_run_id": "control-control", "ingestion_diagnostics": ("wrong-nonce",)}, "wrong-nonce"),
        ("unclean-execution", {"stream_run_id": "control-control", "execution_outcome": "harness-error"}, "SIGKILL cut"),
        ("missing-final", {"stream_run_id": "control-control", "final_status": None}, "final is None"),
        ("failed-final", {"stream_run_id": "control-control", "final_status": "fail"}, "final is 'fail'"),
        ("unverified-teardown", {"stream_run_id": "control-control", "teardown_state": "failed"}, "teardown is unproven"),
        ("bad-storage", {"stream_run_id": "control-control", "storage_diagnostics": ("truncated log",)}, "truncated log"),
    ):
        evaluate(
            f"persistence-cut-{name}",
            lambda overrides=overrides, expected_failure=expected_failure: persistence_cut_control(overrides, expected_failure),
        )

    def evidence_precedence(name: str, overrides: dict, expected: str) -> tuple[bool, str]:
        outcome = evaluate_case(evidence_case, reference_fixture, backend_fixture(**overrides))
        preserved = "runtime observation before evidence escalation" in outcome.reason
        ok = outcome.disposition == expected and (not preserved or expected == "HARNESS_ERROR")
        return ok, f"disposition={outcome.disposition} reason={outcome.reason[:140]}"

    corrupt_log = ("blklogwrites log ended after 0 of 1 entries",)
    evaluate(
        "evidence-panic-plus-corrupt-block-log",
        lambda: evidence_precedence(
            "panic-corrupt-log",
            {"execution_outcome": "panic", "exit_code": None, "storage_diagnostics": corrupt_log},
            "HARNESS_ERROR",
        ),
    )
    evaluate(
        "evidence-requested-power-cut-exit",
        lambda: evidence_precedence(
            "requested-power-cut",
            {"execution_outcome": "power-cut", "exit_code": -signal.SIGKILL},
            "PASS",
        ),
    )
    evaluate(
        "evidence-power-cut-without-sigkill",
        lambda: evidence_precedence(
            "power-cut-without-sigkill",
            {"execution_outcome": "power-cut", "exit_code": 0},
            "HARNESS_ERROR",
        ),
    )
    evaluate(
        "evidence-power-cut-after-failed-final",
        lambda: evidence_precedence(
            "power-cut-failed-final",
            {"execution_outcome": "power-cut", "exit_code": -signal.SIGKILL, "final_status": "fail"},
            "FAIL",
        ),
    )
    evaluate(
        "evidence-timeout-plus-corrupt-block-log",
        lambda: evidence_precedence(
            "timeout-corrupt-log",
            {"execution_outcome": "timeout", "exit_code": None, "storage_diagnostics": corrupt_log},
            "HARNESS_ERROR",
        ),
    )
    evaluate(
        "evidence-failure-plus-failed-capture",
        lambda: evidence_precedence(
            "failure-failed-capture",
            {"exit_code": 1, "ingestion_diagnostics": ("missing-artifact: dedicated serial log",)},
            "HARNESS_ERROR",
        ),
    )
    evaluate(
        "evidence-failure-plus-incomplete-teardown",
        lambda: evidence_precedence(
            "failure-incomplete-teardown",
            {"exit_code": 1, "teardown_state": "failed"},
            "HARNESS_ERROR",
        ),
    )
    evaluate(
        "evidence-valid-panic-remains-panic",
        lambda: evidence_precedence("valid-panic", {"execution_outcome": "panic", "exit_code": None}, "PANIC"),
    )
    passing_outcome = evaluate_case(evidence_case, reference_fixture, backend_fixture())
    if passing_outcome.disposition == "PASS":
        checks.append("valid evidence with a passing candidate remains PASS")
    else:
        internal_failures.append(f"valid passing pair rejected: {passing_outcome.disposition}")

    multi_selection = load_profile(
        "pilot-ext2",
        repo / "test" / "qualification" / "profiles",
        load_case_index(sorted((repo / "test" / "qualification" / "contracts").glob("*/*.json"))),
    )

    def finalization_control(name, message, completed: int, publication_failure: bool = False):
        def function() -> tuple[bool, str]:
            state = RunState()
            state.selection = multi_selection
            state.bundle = EvidenceBundle.create(qualification_root)
            state.run_errors = [message]
            for case_id in multi_selection.case_ids[:completed]:
                state.outcomes[case_id] = CaseOutcome(
                    case_id,
                    "PASS",
                    (
                        RoleResult("candidate", "pass"),
                        RoleResult("reference", "pass"),
                        RoleResult("comparator", "pass"),
                        RoleResult("validator", "pass"),
                    ),
                )
            try:
                if publication_failure:
                    with mock.patch.object(state.bundle, "publish_report", side_effect=RuntimeError(message)) as publish:
                        returncode = finalize_run(state, multi_selection.profile_name, "asterinas")
                    report = publish.call_args.args[0]
                    report_exists = True
                else:
                    returncode = finalize_run(state, multi_selection.profile_name, "asterinas")
                    report_path = state.bundle.root / "report.json"
                    report = json.loads(report_path.read_text(encoding="utf-8")) if report_path.exists() else {}
                    report_exists = report_path.exists()
                outcomes = report.get("outcomes", {})
                total = sum(report.get("dispositions", {}).values())
                partition_ok = (
                    len(outcomes) == len(multi_selection.case_ids)
                    and total == len(multi_selection.case_ids)
                    and sum(1 for item in outcomes.values() if item["disposition"] == "PASS") == completed
                    and sum(1 for item in outcomes.values() if item["disposition"] == "NOT_RUN") == len(multi_selection.case_ids) - completed
                )
                errors_distinct = report.get("run_errors") == [message] and report.get("dispositions", {}).get("HARNESS_ERROR", 0) == 0
                cleanup_ok = not (state.bundle.root / "work").exists()
                artifact_ok = (state.bundle.root / "artifacts" / "harness-error.txt").is_file()
                publication_ok = True
                if publication_failure:
                    publication_ok = bool(report.get("outcomes")) and bool(report.get("run_errors"))
                detected = (
                    returncode == 1 and report_exists and partition_ok and errors_distinct
                    and cleanup_ok and artifact_ok and publication_ok
                )
                detail = (
                    f"rc={returncode} published={report_exists} partition={partition_ok} distinct={errors_distinct} "
                    f"cleanup={cleanup_ok} artifact={artifact_ok} publication={publication_ok}"
                )
                return detected, detail
            finally:
                shutil.rmtree(state.bundle.root, ignore_errors=True)

        return function

    evaluate("finalization-failure-before-boot", finalization_control("before-boot", "injected failure before boot", 0))
    evaluate(
        "finalization-failure-between-paired-executions",
        finalization_control("between-paired", "injected failure between paired executions", 1),
    )
    evaluate(
        "finalization-failure-during-capture",
        finalization_control("during-capture", "injected failure during artifact capture", 1),
    )
    evaluate(
        "finalization-failure-during-publication",
        finalization_control("during-publication", "injected publication failure", 1, publication_failure=True),
    )

    bundle.register_artifact("stdout.log", b"lc02 selftest\n")

    detected_count = sum(1 for control in controls if control.detected)
    for control in controls:
        state = "DETECTED" if control.detected else "NOT-DETECTED"
        print(f"{state} {control.name}: {control.detail}")

    all_detected = detected_count == len(controls)
    report = {
        "run_id": run_id,
        "profile": selection.profile_name,
        "manifest_hash": selection.manifest_hash,
        "payload_hash": selection.payload_hash,
        "selected_count": len(selection.case_ids),
        "dispositions": dict(accounting.counts),
        "controls": {control.name: {"detected": control.detected, "detail": control.detail} for control in controls},
        "controls_detected": detected_count,
        "controls_total": len(controls),
        "internal_failures": internal_failures,
    }

    try:
        bundle.publish_report(report)
        try:
            bundle.publish_report(report)
            internal_failures.append("immutable report accepted a second publication")
        except EvidenceError:
            checks.append("atomic report publication is immutable")
        try:
            EvidenceBundle.create(qualification_root, run_id)
            internal_failures.append("run directory reuse was accepted")
        except EvidenceError:
            checks.append("rerun with the same run id is refused")
    except Exception as error:
        internal_failures.append(f"evidence publication failed: {error}")

    teardown_errors = bundle.teardown()
    if teardown_errors:
        internal_failures.extend("evidence teardown: " + item for item in teardown_errors)

    for failure in internal_failures:
        print(f"INTERNAL-FAIL {failure}")
    for check in checks:
        print(f"CHECK {check}")

    print(f"SELFTEST RESULT: {detected_count}/{len(controls)} controls detected")
    return 0 if all_detected and not internal_failures else 1
