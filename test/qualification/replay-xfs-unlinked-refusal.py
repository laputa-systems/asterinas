# SPDX-License-Identifier: MPL-2.0

import argparse
import hashlib
import json
from pathlib import Path
import secrets
import shutil
import subprocess

from fixtures.xfs_dirty import UNLINKED_IMAGE_SHA256, materialize_unlinked
from qualcore.adapter import initialize_blklogwrites, validate_blklogwrites
from qualcore.lock import LockVerification, write_effective_lock
from qualcore.qemu import AdapterDisk, VmExclusion, qemu_command
from qualcore.results import ResultContext, ingest_result_stream
from qualcore.runner import compare_against_contract, load_selection


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description="Check that XFS refuses a Linux open-unlinked log without writes")
    parser.add_argument("bundle", type=Path, help="passing current xfs-recovery qualification bundle")
    parser.add_argument("output", type=Path, help="new output directory below target/qualification")
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[2]
    results_root = (repo / "target/qualification").resolve()
    bundle, output = args.bundle.resolve(), args.output.resolve()
    if bundle.parent != results_root or output.parent != results_root:
        raise RuntimeError("bundle and output must be direct children of target/qualification")
    report = json.loads((bundle / "report.json").read_text(encoding="utf-8"))
    if (report["profile"], report["candidate"], report["dispositions"]) != (
        "xfs-recovery", "asterinas", {"PASS": 1},
    ) or report["run_errors"] or report["teardown_errors"]:
        raise RuntimeError("a passing xfs-recovery bundle is required")
    names = ("asterinas-kernel", "initramfs.cpio", "xfs-clean.xfs", "inputs.lock.json")
    inputs = {name: bundle / "inputs" / name for name in names}
    for name, path in inputs.items():
        if sha256(path) != report["input_hashes"][name]:
            raise RuntimeError(f"input hash mismatch for {name}")
    qemu = Path(report["backend_identity"]["qemu_resolved_path"])
    if sha256(qemu) != report["backend_identity"]["qemu_sha256"]:
        raise RuntimeError("QEMU hash differs from the paired run")

    selection = load_selection(repo, "xfs-recovery-refusal")
    case = next(iter(selection.cases))
    lock = json.loads(inputs["inputs.lock.json"].read_text(encoding="utf-8"))
    selected = lock["selections"][selection.profile_name]
    if (selection.manifest_hash, selection.payload_hash, list(selection.case_ids)) != (
        selected["manifest_hash"], selected["payload_hash"], selected["case_ids"],
    ):
        raise RuntimeError("refusal selection differs from the pinned lock")
    driver_path = "test/qualification/replay-xfs-unlinked-refusal.py"
    if sha256(Path(__file__)) != lock["harness"]["files"].get(driver_path):
        raise RuntimeError("refusal driver differs from the pinned lock")
    if lock["adapter"]["xfs_images"]["xfs-unlinked.xfs"]["sha256"] != UNLINKED_IMAGE_SHA256:
        raise RuntimeError("open-unlinked image differs from the pinned lock")
    if sha256(inputs["asterinas-kernel"]) != lock["asterinas_build"]["kernel_sha256"]:
        raise RuntimeError("candidate kernel differs from the pinned lock")
    if sha256(inputs["initramfs.cpio"]) != lock["probe"]["initramfs_sha256"]:
        raise RuntimeError("probe initramfs differs from the pinned lock")
    if sha256(inputs["xfs-clean.xfs"]) != lock["adapter"]["xfs_images"]["xfs-clean.xfs"]["sha256"]:
        raise RuntimeError("clean image differs from the pinned lock")
    if sha256(qemu) != lock["qemu"]["sha256"]:
        raise RuntimeError("QEMU differs from the pinned lock")
    prior_effective = bundle / "inputs/effective-inputs.lock.json"
    if sha256(prior_effective) != report["effective_lock_sha256"]:
        raise RuntimeError("positive effective lock differs from the passing report")
    prior = json.loads(prior_effective.read_text(encoding="utf-8"))
    if (report["lock_hash"], prior["policy_lock_sha256"], prior["profile"]) != (
        sha256(inputs["inputs.lock.json"]), sha256(inputs["inputs.lock.json"]), "xfs-recovery",
    ):
        raise RuntimeError("positive report, effective lock and policy lock disagree")
    output.mkdir()
    disk = output / "unlinked.xfs"
    materialize_unlinked(inputs["xfs-clean.xfs"], disk)
    verification = LockVerification(sha256(inputs["inputs.lock.json"]),
        tuple(prior["checked_inputs"]) + ("Linux open-unlinked image",), prior["repository"], lock)
    hashes = {name: sha256(path) for name, path in inputs.items()}
    hashes["xfs-unlinked.xfs"] = sha256(disk)
    hashes["refusal-driver"] = sha256(Path(__file__))
    effective_hash = write_effective_lock(output / "effective-inputs.lock.json", verification,
                                          selection, hashes, report["backend_identity"])
    with VmExclusion(results_root / "vm.lock"):
        for attempt in (1, 2):
            run = output / f"attempt-{attempt}"
            run.mkdir()
            write_log, config, result_path = run / "writes.log", run / "blkdebug.conf", run / "qual.log"
            initialize_blklogwrites(write_log)
            config.write_text("", encoding="utf-8")
            context = ResultContext(f"{output.name}-unlinked-{attempt}", secrets.token_hex(16),
                                    selection.manifest_hash, selection.payload_hash, {case.case_id: case})
            argv = qemu_command(qemu, inputs["asterinas-kernel"], inputs["initramfs.cpio"], result_path,
                                context.run_id, context.nonce, context.manifest_hash, context.payload_hash,
                                case_id=case.case_id, adapter_disk=AdapterDisk(disk, write_log, config,
                                case.payload["disk_serial"], nvme_atomic=True), isolated_network=True,
                                kernel_kind="asterinas")
            (run / "argv.json").write_text(json.dumps(argv, indent=2) + "\n", encoding="utf-8")
            with (run / "console.log").open("wb") as console, subprocess.Popen(
                argv, stdin=subprocess.DEVNULL, stdout=console, stderr=subprocess.STDOUT, start_new_session=True,
            ) as vm:
                try:
                    code = vm.wait(timeout=max(case.deadline_seconds, 180))
                    if code != 0:
                        raise RuntimeError(f"attempt {attempt}: unexpected QEMU exit {code}")
                finally:
                    if vm.poll() is None:
                        vm.kill()
                        vm.wait(timeout=5)
            stream = ingest_result_stream(result_path.read_text(encoding="utf-8"), context)
            records = stream.records.get(case.case_id, [])
            observed = {record["subtest"]: {item["id"]: item["value"] for item in record["assertions"]}
                        for record in records if record["kind"] == "subtest"}
            failures = stream.rendered() + compare_against_contract(case, observed)
            failures.extend(validate_blklogwrites(write_log, expect_writes=False))
            if sha256(disk) != UNLINKED_IMAGE_SHA256:
                failures.append("refused image changed")
            if failures or stream.finals.get(case.case_id, {}).get("status") != "pass":
                raise RuntimeError(f"attempt {attempt}: refusal evidence failed: {failures}")
    outcome = {"profile": selection.profile_name, "case": case.case_id, "disposition": "PASS",
               "policy_lock_sha256": verification.lock_hash, "effective_lock_sha256": effective_hash,
               "input_hashes": hashes, "positive_bundle": bundle.name, "backend_identity": report["backend_identity"],
               "attempts": 2, "d5": "Linux reclaims open-unlinked inodes; Asterinas refuses until XF-08."}
    (output / "report.json").write_text(json.dumps(outcome, indent=2) + "\n", encoding="utf-8")
    print("PASS: Linux open-unlinked dirty image refused with EINVAL and no block writes")


if __name__ == "__main__":
    main()
