#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

from __future__ import annotations

import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import time
import uuid

from materialize import DIRTY_SHA256, digest, validate_clean
from qualcore.initramfs import CpioEntry, newc_archive
from qualcore.lock import DEV_IMAGE

HERE = Path(__file__).resolve().parent
QUALIFICATION = HERE.parents[1]
REPO = QUALIFICATION.parent.parent


def locked(expression: str) -> str:
    return subprocess.run(
        ["jaq", "-er", expression, str(QUALIFICATION / "inputs.lock.json")],
        check=True, capture_output=True, text=True, timeout=30,
    ).stdout.strip()


def guest_archive(source: Path, directory: Path) -> Path:
    executable = directory / (source.stem + "-init")
    environment = os.environ | {
        "ZIG_GLOBAL_CACHE_DIR": str(directory / "zig-global-cache"),
        "ZIG_LOCAL_CACHE_DIR": str(directory / "zig-local-cache"),
        "TMPDIR": str(directory),
    }
    subprocess.run([
        "zig", "cc", "-target", "x86_64-linux-musl", "-nostdlib", "-static",
        "-fno-stack-protector", "-fno-sanitize=undefined", "-Wall", "-Wextra", "-Werror",
        "-Wl,-e,_start", "-o", str(executable), str(source),
    ], check=True, timeout=120, env=environment)
    archive = directory / (source.stem + ".cpio")
    archive.write_bytes(newc_archive([
        CpioEntry("dev", stat.S_IFDIR | 0o755),
        CpioEntry("dev/console", stat.S_IFCHR | 0o600, device=(5, 1)),
        CpioEntry("mnt", stat.S_IFDIR | 0o755),
        CpioEntry("init", stat.S_IFREG | 0o755, executable.read_bytes()),
    ]))
    return archive


def boot(qemu: Path, kernel: Path, archive: Path, disk: Path, marker: str) -> None:
    command = [
        str(qemu), "-accel", "tcg", "-machine", "q35", "-cpu", "max", "-smp", "2",
        "-m", "1024", "-no-reboot", "-display", "none", "-monitor", "none",
        "-serial", "stdio", "-kernel", str(kernel), "-initrd", str(archive),
        "-append", "console=ttyS0 panic=-1 quiet",
        "-drive", f"file={str(disk).replace(',', ',,')},format=raw,if=virtio,cache=writeback",
    ]
    result = subprocess.run(command, capture_output=True, text=True, timeout=180)
    if result.returncode or marker not in result.stdout or "FAILED" in result.stdout:
        raise RuntimeError(f"guest failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")


def repair(disk: Path, *, expect_clean: bool) -> None:
    if ":" in str(REPO) or ":" in str(disk.parent):
        raise ValueError("fixture paths containing colons cannot be mounted by Docker")
    for attempt in range(8):
        name = "xfs-fixture-repair-" + uuid.uuid4().hex
        command = [
            "docker", "run", "--rm", "--pull=never", "--name", name, "--privileged", "-v", f"{REPO}:/root/asterinas",
            "-v", f"{disk.parent}:/fixture", "-v", "asterinas-qualification-nix:/nix",
            "-w", "/root/asterinas", DEV_IMAGE, "/bin/sh", "-ec",
            'tools=$(nix-build --no-out-link test/qualification/adapter/xfsprogs.nix); '
            '"$tools/bin/xfs_repair" -n /fixture/repair.xfs',
        ]
        try:
            result = subprocess.run(command, capture_output=True, text=True, timeout=180)
        finally:
            cleanup = subprocess.run(["docker", "rm", "-f", name], capture_output=True, text=True, timeout=30)
            if cleanup.returncode and "no such container" not in cleanup.stderr.lower():
                raise RuntimeError(f"could not remove fixture container {name}: {cleanup.stderr}")
        text = result.stdout + result.stderr
        if result.returncode == 125 and "switch user" in text and attempt < 7:
            time.sleep(2)
            continue
        if expect_clean and result.returncode == 0:
            return
        if not expect_clean and result.returncode != 0 and "valuable metadata changes" in text.lower():
            return
        raise RuntimeError(f"xfs_repair returned {result.returncode}:\n{text}")


def check(clean: Path, kernel: Path, scratch: Path, dirty: Path | None = None) -> None:
    """Check live generation or the pinned image using Linux and pinned xfsprogs."""
    clean = clean.resolve(strict=True)
    kernel = kernel.resolve(strict=True)
    scratch = scratch.resolve(strict=True)
    if dirty is not None:
        dirty = dirty.resolve(strict=True)
    qemu = Path(locked(".qemu.path"))
    if digest(qemu) != locked(".qemu.sha256") or digest(kernel) != locked(".linux.bzimage_sha256"):
        raise ValueError("Linux or QEMU does not match the qualification lock")
    if subprocess.run(["zig", "version"], check=True, capture_output=True, text=True, timeout=30).stdout.strip() != "0.17.1":
        raise ValueError("live fixture probe requires zig 0.17.1")
    validate_clean(clean)
    if dirty is not None and digest(dirty) != DIRTY_SHA256:
        raise ValueError("dirty fixture does not match the pinned Linux image")
    with tempfile.TemporaryDirectory(prefix="xfs-dirty-", dir=scratch) as temporary:
        directory = Path(temporary)
        image = directory / "image.xfs"
        shutil.copyfile(dirty or clean, image)
        if dirty is None:
            boot(qemu, kernel, guest_archive(HERE / "produce.c", directory), image, "DIRTY_READY")
        repair_image = directory / "repair.xfs"
        shutil.copyfile(image, repair_image)
        repair(repair_image, expect_clean=False)
        boot(qemu, kernel, guest_archive(HERE / "verify.c", directory), image, "RECOVERED_OK")
        shutil.copyfile(image, repair_image)
        repair(repair_image, expect_clean=True)
