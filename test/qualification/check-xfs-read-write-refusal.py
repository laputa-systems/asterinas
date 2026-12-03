# SPDX-License-Identifier: MPL-2.0

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def validate_selection(lock, selection, driver_hash: str) -> None:
    if selection.case_ids != ("xfs.read-write",) or selection.cases[0].payload["disk_image"] != "xfs-clean.xfs":
        raise RuntimeError("candidate-only selection is not the locked clean XFS case")
    if not any(
        entry["case"] == "xfs.read-write" and entry["reason"].partition(";")[0] == "D5 candidate-only refusal"
        for entry in lock["selections"]["xfs-policy"]["excluded"]
    ):
        raise RuntimeError("the locked paired policy does not record this D5 exclusion")
    selected = lock["selections"][selection.profile_name]
    if (selection.manifest_hash, selection.payload_hash, list(selection.case_ids)) != (
        selected["manifest_hash"], selected["payload_hash"], selected["case_ids"],
    ):
        raise RuntimeError("candidate-only selection differs from the pinned lock")
    if driver_hash != lock["harness"]["files"].get("test/qualification/check-xfs-read-write-refusal.py"):
        raise RuntimeError("candidate-only driver differs from the pinned lock")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Check the locked XFS read-write refusal twice",
        epilog="Example: python3 test/qualification/check-xfs-read-write-refusal.py QUALIFIED BUNDLE OUTPUT. "
               "Ctrl-C stops the guest and retains partial evidence; use a new output path to retry.",
    )
    parser.add_argument("qualified", type=Path, help="clean qualification checkout matching the passing bundle")
    parser.add_argument("bundle", type=Path, help="its passing xfs-recovery bundle")
    parser.add_argument("output", type=Path, help="new output directory in this checkout's target/qualification")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    qualified, bundle, output = args.qualified.resolve(), args.bundle.resolve(), args.output.resolve()
    results_root = (repo / "target/qualification").resolve()
    if bundle.parent != (qualified / "target/qualification").resolve() or output.parent != results_root:
        raise RuntimeError("bundle and output must be direct children of their qualification directories")
    commit = subprocess.run(["git", "-C", str(qualified), "rev-parse", "HEAD"], check=True,
                            capture_output=True, text=True, timeout=30).stdout.strip()
    report = json.loads((bundle / "report.json").read_text(encoding="utf-8"))
    if (report["profile"], report["candidate"]) != ("xfs-recovery", "asterinas") or report["run_errors"] or report["teardown_errors"]:
        raise RuntimeError("a passing xfs-recovery bundle is required")
    names = ("asterinas-kernel", "initramfs.cpio", "probe-input.txt", "xfs-clean.xfs", "inputs.lock.json")
    inputs = {name: bundle / "inputs" / name for name in names}
    for name, path in inputs.items():
        if sha256(path) != report["input_hashes"][name]:
            raise RuntimeError(f"input hash mismatch for {name}")
    policy_hash = sha256(inputs["inputs.lock.json"])
    lock = json.loads(inputs["inputs.lock.json"].read_text(encoding="utf-8"))
    if policy_hash != report["lock_hash"] or sha256(qualified / "test/qualification/inputs.lock.json") != policy_hash:
        raise RuntimeError("positive report, copied policy and current checkout policy disagree")
    for relative, expected in lock["harness"]["files"].items():
        if sha256(qualified / relative) != expected:
            raise RuntimeError(f"locked harness input changed: {relative}")
    sys.path.insert(0, str(qualified / "test/qualification"))
    from qualcore.adapter import validate_blklogwrites
    from qualcore.lock import LockVerification, require_current_policy, require_passing_paired_selection, verify_paired_policy, write_effective_lock
    from qualcore.manifest import load_case_index, load_profile
    from qualcore.qemu import VmExclusion, run_qemu
    from qualcore.results import ResultContext, ingest_result_stream
    from qualcore.runner import compare_against_contract
    from qualcore.util import atomic_write_bytes

    base_source = qualified / lock["probe"]["source_path"]
    base_recipe = qualified / lock["probe"]["nix_path"]
    if sha256(base_source) != lock["probe"]["source_sha256"] or sha256(base_recipe) != lock["probe"]["nix_sha256"]:
        raise RuntimeError("base probe source or recipe differs from the pinned lock")
    if sha256(inputs["probe-input.txt"]) != lock["probe"]["input_payload_sha256"]:
        raise RuntimeError("probe payload differs from the pinned lock")
    for name, expected in (
        ("asterinas-kernel", lock["asterinas_build"]["kernel_sha256"]),
        ("initramfs.cpio", lock["probe"]["initramfs_sha256"]),
        ("xfs-clean.xfs", lock["adapter"]["xfs_images"]["xfs-clean.xfs"]["sha256"]),
    ):
        if sha256(inputs[name]) != expected:
            raise RuntimeError(f"{name} differs from the pinned lock")
    qemu = Path(report["backend_identity"]["qemu_resolved_path"])
    if sha256(qemu) != report["backend_identity"]["qemu_sha256"] or sha256(qemu) != lock["qemu"]["sha256"]:
        raise RuntimeError("QEMU differs from the pinned lock")
    effective = bundle / "inputs/effective-inputs.lock.json"
    verified = verify_paired_policy(qualified, inputs["inputs.lock.json"], report, effective)
    require_passing_paired_selection(report, verified.document)
    if verified.repository["asterinas_commit"] != commit:
        raise RuntimeError("qualified checkout changed during verification")
    lock = verified.document

    contracts = sorted((qualified / "test/qualification/contracts").glob("*/*.json"))
    profiles = qualified / "test/qualification/profiles"
    selection = load_profile("xfs-read-write-refusal", profiles, load_case_index(contracts))
    case = next(iter(selection.cases))
    validate_selection(lock, selection, sha256(Path(__file__)))
    output.mkdir()
    hashes = {name: sha256(path) for name, path in inputs.items()}
    hashes["candidate-only-profile"] = sha256(profiles / "xfs-read-write-refusal.json")
    hashes["candidate-only-driver"] = sha256(Path(__file__))
    guest_initramfs = inputs["initramfs.cpio"]
    qualification = "candidate-only selection and probe bound by policy lock"
    verification = LockVerification(policy_hash, verified.checked + (
        "locked source tree and XFS read-write contract", qualification,
    ), verified.repository, lock)
    effective_hash = write_effective_lock(output / "effective-inputs.lock.json", verification,
                                          selection, hashes, report["backend_identity"])
    disk = inputs["xfs-clean.xfs"]
    with VmExclusion(results_root / "vm.lock"):
        for attempt in (1, 2):
            require_current_policy(qualified, inputs["inputs.lock.json"], verified)
            for name, path in inputs.items():
                if sha256(path) != hashes[name]:
                    raise RuntimeError(f"input changed before attempt {attempt}: {name}")
            if sha256(qemu) != lock["qemu"]["sha256"]:
                raise RuntimeError(f"QEMU changed before attempt {attempt}")
            context = ResultContext(f"{output.name}-rw-{attempt}", secrets.token_hex(16),
                                    selection.manifest_hash, selection.payload_hash, {case.case_id: case})
            execution = run_qemu(qemu, inputs["asterinas-kernel"], guest_initramfs, output,
                                 f"attempt-{attempt}", context.run_id, context.nonce, context.manifest_hash,
                                 context.payload_hash, deadline=case.deadline_seconds,
                                 output_budget=case.budget_bytes, case_id=case.case_id, adapter_image=disk,
                                 adapter_serial=case.payload["disk_serial"], isolated_network=True,
                                 kernel_kind="asterinas")
            run = output / f"attempt-{attempt}"
            (run / "argv.json").write_text(json.dumps(execution.command, indent=2) + "\n", encoding="utf-8")
            result = execution.result
            if (result.outcome, result.exit_code, result.teardown_state) != ("exit", 0, "verified-empty"):
                raise RuntimeError(f"attempt {attempt}: invalid guest outcome {result}")
            if execution.adapter_disk is None:
                raise RuntimeError(f"attempt {attempt}: missing adapter disk")
            disk = execution.adapter_disk.image
            stream = ingest_result_stream(execution.qual_log.read_text(encoding="utf-8"), context)
            records = stream.records.get(case.case_id, [])
            observed = {record["subtest"]: {item["id"]: item["value"] for item in record["assertions"]}
                        for record in records if record["kind"] == "subtest"}
            failures = stream.rendered() + compare_against_contract(case, observed)
            failures.extend(validate_blklogwrites(execution.adapter_disk.write_log, expect_writes=False))
            if sha256(disk) != hashes["xfs-clean.xfs"]:
                failures.append("refused image changed")
            if failures or stream.finals.get(case.case_id, {}).get("status") != "pass":
                raise RuntimeError(f"attempt {attempt}: refusal evidence failed: {failures}")
    require_current_policy(qualified, inputs["inputs.lock.json"], verified)
    for name, path in inputs.items():
        if sha256(path) != hashes[name]:
            raise RuntimeError(f"input changed during the run: {name}")
    if sha256(qemu) != lock["qemu"]["sha256"]:
        raise RuntimeError("QEMU changed during the run")
    verify_paired_policy(qualified, inputs["inputs.lock.json"], report, effective)
    outcome = {"profile": selection.profile_name, "case": case.case_id, "disposition": "PASS",
               "policy_lock_sha256": policy_hash, "effective_lock_sha256": effective_hash,
               "input_hashes": hashes, "positive_bundle": bundle.name, "backend_identity": report["backend_identity"],
               "attempts": 2, "evidence_class": qualification,
               "d5": "Linux mounts the clean image read-write; Asterinas intentionally returns EROFS."}
    atomic_write_bytes(output / "report.json", (json.dumps(outcome, indent=2) + "\n").encode("utf-8"))
    print("PASS: clean XFS read-write mount refused with EROFS and no block writes on both attempts")
    return 0


if __name__ == "__main__":
    caught = []
    def interrupt(signum, frame):
        caught.append(signum)
        signal.signal(signum, signal.SIG_DFL)
        raise KeyboardInterrupt
    signals = (signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT)
    previous = {signum: signal.signal(signum, interrupt) for signum in signals}
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        print("interrupted; partial evidence remains and a new output path is needed to retry", file=sys.stderr, flush=True)
        signum = caught[0] if caught else signal.SIGINT
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)
        raise SystemExit(128 + signum)
    except Exception as error:
        print(f"HARNESS_ERROR {type(error).__name__}: {error}", file=sys.stderr)
        raise SystemExit(1)
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)
