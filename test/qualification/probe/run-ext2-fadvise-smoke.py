# SPDX-License-Identifier: MPL-2.0
"""Run an already-built static ext2-fadvise-init on a fresh cloned fixture."""

import argparse
import hashlib
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path


def archive(init: Path, output: Path) -> None:
    result = bytearray()
    for name, mode, data in (
        ("dev", 0o40755, b""), ("sys", 0o40755, b""),
        ("mnt", 0o40755, b""), ("init", 0o100755, init.read_bytes()),
        ("TRAILER!!!", 0, b""),
    ):
        encoded = name.encode() + b"\0"
        fields = (1, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(encoded), 0)
        result.extend(b"070701" + "".join(f"{field:08X}" for field in fields).encode())
        result.extend(encoded)
        result.extend(b"\0" * (-len(result) % 4))
        result.extend(data)
        result.extend(b"\0" * (-len(result) % 4))
    result.extend(b"\0" * (-len(result) % 512))
    output.write_bytes(result)


class Interrupted(Exception):
    pass


def check_interrupted(interrupted: list[int]) -> None:
    if interrupted:
        raise Interrupted


def main(interrupted: list[int]) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("kernel", "disk", "init", "work", "qemu"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=180)
    args = parser.parse_args()
    for name in ("kernel", "disk", "init", "qemu"):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    work = args.work.resolve()
    work.mkdir(parents=True, exist_ok=False)
    for name in ("kernel", "disk", "init"):
        path = getattr(args, name)
        print(f"{name}={path} sha256={hashlib.sha256(path.read_bytes()).hexdigest()}", flush=True)
    check_interrupted(interrupted)
    image = work / "disk.ext2"
    if sys.platform == "darwin":
        subprocess.run(["cp", "-c", str(args.disk), str(image)], check=True)
    else:
        shutil.copyfile(args.disk, image)
    check_interrupted(interrupted)
    initramfs = work / "init.cpio"
    archive(args.init, initramfs)
    command = [str(args.qemu), "-accel", "tcg", "-machine", "q35", "-cpu", "max",
               "-smp", "2", "-m", "1024", "-no-reboot", "-display", "none",
               "-monitor", "none", "-serial", "stdio", "-drive",
               f"if=none,id=disk,file={image},format=raw,cache=writeback", "-device",
               "virtio-blk-pci,drive=disk,disable-legacy=on,disable-modern=off",
               "-kernel", str(args.kernel), "-initrd", str(initramfs), "-append",
               "console=ttyS0 earlycon loglevel=error panic=-1"]
    check_interrupted(interrupted)
    log = work / "serial.log"
    with log.open("wb") as output:
        guest = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=output,
                                 stderr=subprocess.STDOUT, start_new_session=True)
        try:
            deadline = time.monotonic() + args.timeout
            while time.monotonic() < deadline:
                check_interrupted(interrupted)
                content = log.read_bytes()
                if b"FADVISE_EXIT=" in content:
                    for line in content.decode(errors="replace").splitlines():
                        if "-resident=" in line or "fd-errors=" in line or "FADVISE_EXIT=" in line:
                            print(line, flush=True)
                    if b"FADVISE_EXIT=0" not in content:
                        raise RuntimeError("guest probe failed")
                    return
                if guest.poll() is not None:
                    raise RuntimeError(f"guest exited early: {guest.returncode}; see {log}")
                time.sleep(0.25)
            raise RuntimeError(f"guest timed out; see {log}")
        finally:
            if guest.poll() is None:
                try:
                    os.killpg(guest.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                guest.wait(timeout=5)


def run() -> None:
    interrupted: list[int] = []

    def on_signal(signum: int, _frame: object) -> None:
        if not interrupted:
            interrupted.append(signum)

    handled = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT)
    previous = {signum: signal.signal(signum, on_signal) for signum in handled}
    try:
        try:
            main(interrupted)
        except Interrupted:
            pass
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)
    if interrupted:
        signum = interrupted[0]
        print("interrupted; guest stopped and partial results retained", file=sys.stderr)
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)


if __name__ == "__main__":
    run()
