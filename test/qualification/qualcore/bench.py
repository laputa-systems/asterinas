# SPDX-License-Identifier: MPL-2.0
import math
import os
import platform
import stat
import statistics
import subprocess
import sys
from pathlib import Path

from . import lock
from .errors import QualificationError
from .evidence import EvidenceBundle
from .initramfs import CpioEntry, newc_archive, probe_entries
from .linux_cgroup import CgroupUnavailable, delegated_cgroup
from .qemu import QemuError, VmExclusion
from .runner import (
    BackendEvidence, RunFailure, RunSnapshot, _backend_json, evaluate_case, execute_backend,
    load_selection, reference_kernel_config, verify_copied_input_hashes,
)
from .util import atomic_write_bytes, canonical_json, read_json_file, sha256_bytes, sha256_canonical


FILES = {"linux-bzImage": "mainline-bzImage", "asterinas-kernel": "asterinas-kernel-performance",
         "initramfs.cpio": "xsh.cpio"}
Q = Path("test/qualification")
ERRORS = (OSError, ValueError, CgroupUnavailable, lock.LockError, QemuError, RunFailure, QualificationError, KeyError, TypeError)


def workload(repo: Path, xsh: bytes, probe: bytes) -> bytes:
    entries = probe_entries(probe, b"")
    entries.extend([
        CpioEntry("tmp", stat.S_IFDIR | 0o1777),
        CpioEntry("xsh", stat.S_IFREG | 0o755, xsh),
        CpioEntry("orchestrate.xsh", stat.S_IFREG | 0o644, (repo / Q / "workloads/orchestrate.xsh").read_bytes()),
    ])
    return newc_archive(entries)


def source(repo: Path) -> dict[str, object]:
    if lock._git_output(repo, ["status", "--porcelain"], "performance tree").strip():
        raise ValueError("performance preparation requires a clean checkout")
    return {
        "commit": lock._git_output(repo, ["rev-parse", "HEAD"], "performance revision").strip(),
        "source_sha256": lock.asterinas_source_tree_hash(repo),
        "linux": read_json_file(repo / Q / "linux/mainline.json"),
        "config_sha256": lock._sha256_file(repo / Q / "linux/config"),
        "qualification_lock_sha256": lock._sha256_file(repo / lock.LOCK_PATH),
        "xsh_sha256": load_selection(repo, "perf-xsh").cases[0].payload["xsh_sha256"],
    }


def prepare(repo: Path, xsh: bytes, receipt: Path) -> None:
    before = source(repo)
    dev = read_json_file(repo / lock.LOCK_PATH)["dev_container"]
    if dev != {"image": lock.DEV_IMAGE, "digest": lock._docker_image_digest()}:
        raise ValueError("qualification container drift")
    cache = receipt.parent
    cache.mkdir(parents=True, exist_ok=True)
    lock._docker_build(repo, (
        'set -eu; result=$(nix-build --no-out-link test/qualification/linux/mainline.nix); '
        f'cp -L "$result/bzImage" {lock.CACHE_DIR}/mainline-bzImage.tmp; '
        f'mv {lock.CACHE_DIR}/mainline-bzImage.tmp {lock.CACHE_DIR}/mainline-bzImage'
    ), "mainline reference")
    lock.build_probe(repo, performance=True)
    archive = workload(repo, xsh, (cache / "performance-probe").read_bytes())
    atomic_write_bytes(cache / "xsh.cpio", archive)
    lock.build_asterinas(repo, performance=True)
    if source(repo) != before:
        raise ValueError("source changed during preparation")
    record = {"source": before, "container": dev,
              "artifacts": {name: lock._sha256_file(cache / name) for name in FILES.values()}}
    atomic_write_bytes(receipt, (canonical_json(record) + "\n").encode())


def measurements(evidence: BackendEvidence) -> dict[str, float]:
    values = {key: result["value"] for key, result in evidence.observed["perf.xsh"].items()}
    if any(value <= 0 for key, value in values.items() if key.endswith("-ns")):
        raise ValueError("invalid elapsed time")
    values["vm-wall-ns"] = round(evidence.duration_seconds * 1e9)
    if not evidence.usage or not evidence.usage.get("vm-cpu-us"):
        raise ValueError("missing VM CPU accounting")
    values.update({key: value for key, value in evidence.usage.items() if value is not None})
    for phase in ("first", "repeat"):
        values[f"orchestration-{phase}-jobs-per-second"] = 4_000_000_000 / values[f"orchestration-{phase}-ns"]
    return {key: value for key, value in values.items() if value or not key.endswith("-peak-kib")}


def summary(rows: list[dict[str, float]]) -> dict[str, dict[str, float]]:
    output = {}
    for key in sorted(set.intersection(*(set(row) for row in rows))):
        values = sorted(row[key] for row in rows)
        output[key] = {"min": values[0], "median": statistics.median(values),
                       "p90": values[math.ceil(0.9 * len(values)) - 1], "max": values[-1]}
    return output


def quiet(*args: str) -> None:
    if subprocess.run(["perf-gate-ready", *args], check=False).returncode:
        raise ValueError("host busy or quiet-host check unavailable")


def run_pairs(repo: Path, bundle: EvidenceBundle, record: dict, trials: int) -> dict:
    selection = load_selection(repo, "perf-xsh")
    case = selection.cases[0]
    qemu = read_json_file(repo / lock.LOCK_PATH)["qemu"]
    expected = {key: record["artifacts"][name] for key, name in FILES.items()}
    for key, name in FILES.items():
        bundle.register_file(key, repo / lock.CACHE_DIR / name)
    expected["linux-config"] = record["source"]["config_sha256"]
    bundle.register_file("linux-config", repo / Q / "linux/config")
    expected["inputs.lock.json"] = sha256_canonical(record)
    bundle.register_artifact("inputs.lock.json", canonical_json(record).encode())
    inputs = {name: bundle.artifacts_dir / name for name in expected}
    drift = verify_copied_input_hashes(inputs, expected)
    if drift:
        raise ValueError("prepared input drift: " + "; ".join(drift))
    snapshot = RunSnapshot(
        policy_hash=sha256_canonical(record), qemu_path=Path(qemu["path"]),
        qemu_resolved_path=Path(qemu["resolved_path"]), qemu_version=qemu["version"],
        qemu_sha256=qemu["sha256"], manifest_hash=selection.manifest_hash,
        payload_hash=selection.payload_hash, case_ids=selection.case_ids,
        expected_hashes=expected, initramfs_path=inputs["initramfs.cpio"],
    )
    config = reference_kernel_config(inputs["linux-bzImage"])
    bundle.register_artifact("mainline.config", config.encode())
    bundle.register_artifact("cpuinfo", Path("/proc/cpuinfo").read_bytes())

    def launch(kind: str, label: str, deadline: float) -> BackendEvidence:
        quiet()
        evidence = execute_backend(repo, bundle, inputs, snapshot, selection, label,
                                   backend=kind, deadline=deadline)
        bundle.register_artifact(f"{label}/vm.json", canonical_json(_backend_json(evidence)).encode())
        quiet("-1")
        if evidence.killed_descendant_pids:
            raise ValueError(f"{label} required forced cleanup")
        return evidence

    calibration = launch("linux", "calibration", case.deadline_seconds)
    check = evaluate_case(case, calibration, calibration)
    if check.disposition != "PASS":
        raise ValueError(f"Linux calibration failed: {check.reason}")
    measurements(calibration)
    deadline = case.deadline_seconds
    if max(60, 10 * calibration.duration_seconds) != deadline:
        raise ValueError("Linux calibration outside the frozen deadline, requalify separately")
    bundle.register_artifact("deadline.json", canonical_json({"seconds": deadline}).encode())
    rows: dict[str, list[dict[str, float]]] = {"linux": [], "asterinas": []}
    for trial in range(trials):
        order = tuple(rows) if trial % 2 == 0 else tuple(reversed(rows))
        pair = {kind: launch(kind, f"{trial:03}-{kind}", deadline) for kind in order}
        outcome = evaluate_case(case, pair["linux"], pair["asterinas"])
        if outcome.disposition != "PASS":
            raise ValueError(f"pair {trial}: {outcome.disposition} {outcome.reason}")
        for kind in rows:
            rows[kind].append(measurements(pair[kind]))
    if record["source"] != source(repo):
        raise ValueError("source drift after trials")
    return {"status": "diagnostic", "host": platform.uname()._asdict(), "qemu": qemu,
            "inputs": record, "deadline_seconds": deadline, "samples": rows,
            "summary": {kind: summary(data) for kind, data in rows.items()}}


def bench(repo: Path, xsh_path: Path, trials: int, prepare_only: bool) -> int:
    try:
        if trials < 10:
            raise ValueError("mainline diagnostics require at least ten pairs")
        xsh = xsh_path.read_bytes()
        if sha256_bytes(xsh) != load_selection(repo, "perf-xsh").cases[0].payload["xsh_sha256"]:
            raise ValueError("wrong XSH release")
        receipt = repo / lock.CACHE_DIR / "performance.json"
        root = repo / "target/qualification"
        with VmExclusion(root / "vm.lock"):
            if prepare_only:
                quiet()
                prepare(repo, xsh, receipt)
                print(receipt)
                return 0
            record = read_json_file(receipt)
            if record["source"] != source(repo):
                raise ValueError("stale performance inputs, run --prepare")
            delegated_cgroup()
            if not os.access("/dev/kvm", os.R_OK | os.W_OK):
                raise ValueError("KVM unavailable")
            bundle = EvidenceBundle.create(root)
            print(bundle.report_path, flush=True)
            try:
                report = run_pairs(repo, bundle, record, trials)
            except ERRORS + (KeyboardInterrupt,) as error:
                bundle.publish_report({"status": "incomplete", "reason": str(error), "inputs": record,
                                       "cleanup": bundle.teardown()})
                raise
            cleanup = bundle.teardown()
            if cleanup:
                bundle.publish_report({"status": "incomplete", "cleanup": cleanup, "inputs": record})
                raise ValueError("failed run directory teardown")
            bundle.publish_report(report)
            return 0
    except ERRORS as error:
        print(f"BENCH_ERROR {error}", file=sys.stderr)
        return 2
