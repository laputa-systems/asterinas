# SPDX-License-Identifier: MPL-2.0

import argparse
import hashlib
import json
from pathlib import Path
import secrets

from fixtures.xfs_dirty import EFI_IMAGE_SHA256, UNLINKED_IMAGE_SHA256, materialize_efi, materialize_unlinked
from qualcore.adapter import validate_blklogwrites
from qualcore.lock import LockVerification, require_current_policy, require_passing_paired_selection, verify_paired_policy, write_effective_lock
from qualcore.qemu import VmExclusion, run_qemu
from qualcore.results import ResultContext, ingest_result_stream
from qualcore.runner import compare_against_contract, load_selection
from run import run_with_interrupt_policy


CONTROLS = {
    "xfs.refuse-unlinked": (
        "xfs-unlinked.xfs", UNLINKED_IMAGE_SHA256, materialize_unlinked,
        "Linux reclaims open-unlinked inodes; Asterinas refuses until XF-08.",
    ),
    "xfs.refuse-rmap-nonatomic": (
        "xfs-efi-cut.xfs", EFI_IMAGE_SHA256, materialize_efi,
        "Linux replays on virtio; Asterinas requires atomic writes for recovery.",
    ),
}


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description="Check that the selected XFS dirty image is refused without writes")
    parser.add_argument("bundle", type=Path, help="passing current xfs-recovery qualification bundle")
    parser.add_argument("output", type=Path, help="new output directory below target/qualification")
    parser.add_argument(
        "--case", choices=tuple(CONTROLS), default="xfs.refuse-unlinked",
        help="check either open-unlinked recovery or completed reverse-map recovery on a device without atomic writes",
    )
    args = parser.parse_args()
    image_name, image_hash, materialize, policy_reason = CONTROLS[args.case]
    repo = Path(__file__).resolve().parents[2]
    results_root = (repo / "target/qualification").resolve()
    bundle, output = args.bundle.resolve(), args.output.resolve()
    if bundle.parent != results_root or output.parent != results_root:
        raise RuntimeError("bundle and output must be direct children of target/qualification")
    report = json.loads((bundle / "report.json").read_text(encoding="utf-8"))
    if (report["profile"], report["candidate"]) != ("xfs-recovery", "asterinas") or report["run_errors"] or report["teardown_errors"]:
        raise RuntimeError("a passing xfs-recovery bundle is required")
    names = ("asterinas-kernel", "initramfs.cpio", "xfs-clean.xfs", "inputs.lock.json")
    inputs = {name: bundle / "inputs" / name for name in names}
    for name, path in inputs.items():
        if sha256(path) != report["input_hashes"][name]:
            raise RuntimeError(f"input hash mismatch for {name}")
    qemu = Path(report["backend_identity"]["qemu_resolved_path"])
    if sha256(qemu) != report["backend_identity"]["qemu_sha256"]:
        raise RuntimeError("QEMU hash differs from the paired run")

    prior_effective = bundle / "inputs/effective-inputs.lock.json"
    verified = verify_paired_policy(repo, inputs["inputs.lock.json"], report, prior_effective)
    require_passing_paired_selection(report, verified.document)
    selection = load_selection(repo, "xfs-recovery-refusal")
    case = selection.case_map[args.case]
    lock = verified.document
    selected = lock["selections"][selection.profile_name]
    if (selection.manifest_hash, selection.payload_hash, list(selection.case_ids)) != (
        selected["manifest_hash"], selected["payload_hash"], selected["case_ids"],
    ):
        raise RuntimeError("refusal selection differs from the pinned lock")
    driver_path = "test/qualification/replay-xfs-unlinked-refusal.py"
    if sha256(Path(__file__)) != lock["harness"]["files"].get(driver_path):
        raise RuntimeError("refusal driver differs from the pinned lock")
    if case.payload["disk_image"] != image_name or lock["adapter"]["xfs_images"][image_name]["sha256"] != image_hash:
        raise RuntimeError("refusal image differs from the pinned lock")
    if sha256(inputs["asterinas-kernel"]) != lock["asterinas_build"]["kernel_sha256"]:
        raise RuntimeError("candidate kernel differs from the pinned lock")
    if sha256(inputs["initramfs.cpio"]) != lock["probe"]["initramfs_sha256"]:
        raise RuntimeError("probe initramfs differs from the pinned lock")
    if sha256(inputs["xfs-clean.xfs"]) != lock["adapter"]["xfs_images"]["xfs-clean.xfs"]["sha256"]:
        raise RuntimeError("clean image differs from the pinned lock")
    if sha256(qemu) != lock["qemu"]["sha256"]:
        raise RuntimeError("QEMU differs from the pinned lock")
    output.mkdir()
    source_disk = output / image_name
    materialize(inputs["xfs-clean.xfs"], source_disk)
    verification = LockVerification(verified.lock_hash,
        verified.checked + (image_name,), verified.repository, lock)
    hashes = {name: sha256(path) for name, path in inputs.items()}
    hashes[image_name] = sha256(source_disk)
    hashes["refusal-driver"] = sha256(Path(__file__))
    effective_hash = write_effective_lock(output / "effective-inputs.lock.json", verification,
                                          selection, hashes, report["backend_identity"])
    with VmExclusion(results_root / "vm.lock"):
        for attempt in (1, 2):
            require_current_policy(repo, inputs["inputs.lock.json"], verified)
            for name, path in inputs.items():
                if sha256(path) != hashes[name]:
                    raise RuntimeError(f"input changed before attempt {attempt}: {name}")
            context = ResultContext(f"{output.name}-{attempt}", secrets.token_hex(16),
                                    selection.manifest_hash, selection.payload_hash, {case.case_id: case})
            execution = run_qemu(qemu, inputs["asterinas-kernel"], inputs["initramfs.cpio"], output,
                                 f"attempt-{attempt}", context.run_id, context.nonce, context.manifest_hash,
                                 context.payload_hash, deadline=max(case.deadline_seconds, 180),
                                 output_budget=case.budget_bytes, case_id=case.case_id, adapter_image=source_disk,
                                 adapter_serial=case.payload["disk_serial"], adapter_nvme_atomic=case.payload["adapter_nvme_atomic"],
                                 isolated_network=True, kernel_kind="asterinas")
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
            if sha256(disk) != image_hash:
                failures.append("refused image changed")
            if failures or stream.finals.get(case.case_id, {}).get("status") != "pass":
                raise RuntimeError(f"attempt {attempt}: refusal evidence failed: {failures}")
    require_current_policy(repo, inputs["inputs.lock.json"], verified)
    for name, path in inputs.items():
        if sha256(path) != hashes[name]:
            raise RuntimeError(f"input changed during the run: {name}")
    verify_paired_policy(repo, inputs["inputs.lock.json"], report, prior_effective)
    outcome = {"profile": selection.profile_name, "case": case.case_id, "disposition": "PASS",
               "policy_lock_sha256": verification.lock_hash, "effective_lock_sha256": effective_hash,
               "input_hashes": hashes, "positive_bundle": bundle.name, "backend_identity": report["backend_identity"],
               "attempts": 2, "d5": policy_reason}
    (output / "report.json").write_text(json.dumps(outcome, indent=2) + "\n", encoding="utf-8")
    print(f"PASS: {case.case_id} refused with EINVAL and no block writes")
    return 0


if __name__ == "__main__":
    raise SystemExit(run_with_interrupt_policy(main))
