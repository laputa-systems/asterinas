# SPDX-License-Identifier: MPL-2.0

import argparse
import hashlib
import json
from pathlib import Path
import secrets
import shutil
import signal
import subprocess
import time

from qualcore.adapter import initialize_blklogwrites
from qualcore.persistence import is_flush, parse_records, reconstruct_after_flush
from qualcore.qemu import AdapterDisk, VmExclusion, qemu_command
from qualcore.results import ResultContext, ingest_result_stream
from qualcore.runner import compare_against_contract, load_selection


CHECKPOINT_SECTOR = 64
SUPERBLOCK_SECTOR = 2
CUT_RECORDS = [(9552, 8, 0), (0, 0, 1), (64, 1, 0), (0, 0, 1)]


def sha256(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def boot(
    directory: Path,
    source: Path,
    kernel: Path,
    initramfs: Path,
    qemu: Path,
    context: ResultContext,
    *,
    nvme: bool,
    cut_before_clean: bool = False,
) -> None:
    directory.mkdir()
    disk = directory / "disk.img"
    log = directory / "blklogwrites.log"
    config = directory / "blkdebug.conf"
    shutil.copyfile(source, disk)
    initialize_blklogwrites(log)
    config.write_text(
        f'[inject-error]\nevent = "none"\niotype = "write"\nsector = "{SUPERBLOCK_SECTOR}"\n'
        'errno = "5"\ndelay-ns = "30000000000"\n' if cut_before_clean else "",
        encoding="utf-8",
    )
    result_path = directory / "qual.log"
    case_id, case = next(iter(context.cases.items()))
    argv = qemu_command(
        qemu, kernel, initramfs, result_path, context.run_id, context.nonce,
        context.manifest_hash, context.payload_hash, case_id=case_id,
        adapter_disk=AdapterDisk(disk, log, config, case.payload["disk_serial"], nvme_recovery=nvme),
        isolated_network=True, kernel_kind="asterinas" if nvme else "linux",
    )
    (directory / "argv.json").write_text(json.dumps(argv, indent=2) + "\n", encoding="utf-8")
    with (directory / "console.log").open("wb") as console, subprocess.Popen(
        argv, stdin=subprocess.DEVNULL, stdout=console, stderr=subprocess.STDOUT,
        start_new_session=True,
    ) as vm:
        try:
            if cut_before_clean:
                await_checkpoint_flush(vm, log, case.deadline_seconds)
                vm.kill()
            exit_code = vm.wait(timeout=case.deadline_seconds)
            if exit_code != (-signal.SIGKILL if cut_before_clean else 0):
                raise RuntimeError(f"{directory.name}: unexpected QEMU exit {exit_code}")
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=5)
    stream = ingest_result_stream(result_path.read_text(encoding="utf-8"), context)
    if cut_before_clean:
        if case_id in stream.finals or stream.categories() != {"missing-final-record"}:
            raise RuntimeError(f"invalid result stream at the cut: {stream.rendered()}")
        return

    failures = stream.rendered()
    records = stream.records.get(case_id, [])
    observed = {
        record["subtest"]: {item["id"]: item["value"] for item in record["assertions"]}
        for record in records if record["kind"] == "subtest"
    }
    failures.extend(compare_against_contract(case, observed))
    if failures or stream.finals.get(case_id, {}).get("status") != "pass":
        raise RuntimeError(f"{directory.name}: invalid retry result {failures}")
    print(f"{directory.name}: all recovery assertions passed")


def await_checkpoint_flush(vm: subprocess.Popen, log: Path, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while vm.poll() is None and time.monotonic() < deadline:
        try:
            records = parse_records(log)
        except ValueError:
            # blklogwrites can expose a partial record while QEMU appends it.
            records = []
        if len(records) == 4 and records[2].sector == CHECKPOINT_SECTOR and is_flush(records[3]):
            return
        time.sleep(0.02)
    raise RuntimeError("did not observe the checkpoint flush during the bounded run")


def main() -> None:
    parser = argparse.ArgumentParser(description="Interrupt ext4 recovery between checkpoint and clean stamp")
    parser.add_argument("bundle", type=Path, help="passing ext4-recovery qualification bundle")
    parser.add_argument("output", type=Path, help="new output directory below target/qualification")
    arguments = parser.parse_args()
    bundle = arguments.bundle.resolve()
    output = arguments.output.resolve()
    repo = Path(__file__).resolve().parents[2]
    results_root = (repo / "target/qualification").resolve()
    if bundle.parent != results_root or output.parent != results_root:
        raise RuntimeError("bundle and output must be direct children of target/qualification")
    report = json.loads((bundle / "report.json").read_text(encoding="utf-8"))
    selection = load_selection(repo, "ext4-recovery")
    if (report["profile"], report["dispositions"], report["manifest_hash"], report["payload_hash"]) != (
        "ext4-recovery", {"PASS": 1}, selection.manifest_hash, selection.payload_hash,
    ) or report["run_errors"] or report["teardown_errors"]:
        raise RuntimeError("a passing current ext4-recovery bundle is required")

    names = ("adapter-recovery.ext4", "asterinas-kernel-rw", "linux-bzImage", "initramfs.cpio")
    inputs = {name: bundle / "inputs" / name for name in names}
    for name, path in inputs.items():
        if sha256(path) != report["input_hashes"][name]:
            raise RuntimeError(f"input hash mismatch for {name}")
    backend = report["backend_identity"]
    qemu = Path(backend["qemu_resolved_path"])
    if sha256(qemu) != backend["qemu_sha256"]:
        raise RuntimeError("QEMU hash differs from the paired run")

    seed = inputs["adapter-recovery.ext4"]
    initramfs = inputs["initramfs.cpio"]
    cases = {case.case_id: case for case in selection.cases}
    output.mkdir()

    def context(label: str) -> ResultContext:
        return ResultContext(
            f"{output.name}-{label}", secrets.token_hex(16), selection.manifest_hash,
            selection.payload_hash, cases,
        )

    with VmExclusion(results_root / "vm.lock"):
        cut = output / "cut"
        boot(
            cut, seed, inputs["asterinas-kernel-rw"], initramfs, qemu, context("cut"),
            nvme=True, cut_before_clean=True,
        )
        records = parse_records(cut / "blklogwrites.log")
        if [(record.sector, record.nr_sectors, record.flags) for record in records] != CUT_RECORDS:
            raise RuntimeError("cut must retain only the home write, checkpoint, and their flushes")
        interrupted = output / "checkpointed-dirty.ext4"
        if reconstruct_after_flush(seed, cut / "blklogwrites.log", interrupted) != len(CUT_RECORDS):
            raise RuntimeError("replayed an unexpected cut")
        with interrupted.open("rb") as image:
            image.seek(SUPERBLOCK_SECTOR * 512 + 96)
            recovery_required = int.from_bytes(image.read(4), "little") & 4
            image.seek(CHECKPOINT_SECTOR * 512 + 28)
            journal_start = int.from_bytes(image.read(4), "big")
        if not recovery_required or journal_start != 0:
            raise RuntimeError("expected an empty journal and an ext4 recovery flag after the cut")
        print("cut: journal checkpoint durable and ext4 recovery flag still set")
        for label, kernel, nvme in (
            ("candidate", "asterinas-kernel-rw", True),
            ("reference", "linux-bzImage", False),
        ):
            boot(output / label, interrupted, inputs[kernel], initramfs, qemu, context(label), nvme=nvme)


if __name__ == "__main__":
    main()
