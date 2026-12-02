# SPDX-License-Identifier: MPL-2.0
"""Run the standalone ext4 batch guest checks on fresh copies of one image.

Build ext4-batch-init.c statically for x86-64 three times: normally, with
-DTEST_IDLE, and with -DTEST_FAULT. Pass those binaries, the candidate kernel,
and an unused clean ext4 fixture to this script. It preserves all three images
and serial logs under a new work directory. Check smoke.ext4 and idle.ext4 with
Linux e2fsck -fn; recover a copy of fault.ext4 with e2fsck -fy, then check it
with e2fsck -fn. Inspect /idle-writeback on idle.ext4 with debugfs.
"""

import argparse
import hashlib
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path


class Interrupted(Exception):
    pass


class GuestExited(Exception):
    def __init__(self, kind: str, status: int, log: Path) -> None:
        super().__init__(f"{kind}: guest exited with status {status} before its pass marker; see {log}")
        self.status = status


def check_interrupted(signals: list[int]) -> None:
    if signals:
        raise Interrupted


def stop_guest(guest: subprocess.Popen) -> None:
    try:
        os.killpg(guest.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    try:
        guest.wait(timeout=2)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"guest {guest.pid} did not exit after SIGKILL") from error


def archive(init: Path, output: Path) -> None:
    content = init.read_bytes()
    result = bytearray()
    for name, mode, data in (
        ("dev", 0o40755, b""), ("proc", 0o40755, b""),
        ("sys", 0o40755, b""), ("mnt", 0o40755, b""),
        ("init", 0o100755, content), ("TRAILER!!!", 0, b""),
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


def run_case(args: argparse.Namespace, kind: str, init: Path, marker: bytes,
             interrupted: list[int]) -> None:
    check_interrupted(interrupted)
    image = args.work / f"{kind}.ext4"
    log = args.work / f"{kind}.log"
    initramfs = args.work / f"{kind}.cpio"
    if sys.platform == "darwin":
        subprocess.run(["cp", "-c", str(args.disk), str(image)], check=True)
    else:
        shutil.copyfile(args.disk, image)
    check_interrupted(interrupted)
    archive(init, initramfs)
    check_interrupted(interrupted)
    qemu = [str(args.qemu), "-accel", "tcg", "-machine", "q35", "-cpu", "max",
            "-smp", "2", "-m", "1024", "-no-reboot", "-display", "none",
            "-monitor", "none", "-serial", "stdio"]
    if kind == "fault":
        config = args.work / "fault-blkdebug.conf"
        config.write_text('[inject-error]\nevent = "none"\niotype = "flush"\nerrno = "5"\nonce = "on"\n')
        qemu += ["-blockdev", f"node-name=file,driver=file,filename={image},cache.direct=off,cache.no-flush=off",
                 "-blockdev", "node-name=raw,driver=raw,file=file",
                 "-blockdev", f"node-name=disk,driver=blkdebug,image=raw,config={config}"]
    else:
        qemu += ["-drive", f"if=none,id=disk,file={image},format=raw,cache=writeback"]
    qemu += ["-device", "nvme,id=adapter-controller,serial=qual-lc06-adapter",
             "-device", "nvme-ns,bus=adapter-controller,nsid=1,drive=disk,atomic.nawun=1,atomic.nawupf=1",
             "-kernel", str(args.kernel), "-initrd", str(initramfs),
             "-append", "console=ttyS0 earlycon loglevel=error panic=-1"]
    with log.open("wb") as output:
        guest = subprocess.Popen(qemu, stdin=subprocess.DEVNULL, stdout=output,
                                 stderr=subprocess.STDOUT, start_new_session=True)
        try:
            check_interrupted(interrupted)
            deadline = time.monotonic() + args.timeout
            while time.monotonic() < deadline:
                check_interrupted(interrupted)
                if marker in log.read_bytes():
                    print(f"{kind}: guest marker observed")
                    return
                if guest.poll() is not None:
                    raise GuestExited(kind, guest.returncode, log)
                time.sleep(0.25)
            raise RuntimeError(f"{kind}: guest timed out; see {log}")
        finally:
            stop_guest(guest)


def main(interrupted: list[int]) -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("kernel", "disk", "init-smoke", "init-idle", "init-fault", "work", "qemu"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=180)
    args = parser.parse_args()
    for name in ("kernel", "disk", "init_smoke", "init_idle", "init_fault", "qemu"):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    args.work = args.work.resolve()
    args.work.mkdir(parents=True, exist_ok=False)
    for name in ("kernel", "disk", "init_smoke", "init_idle", "init_fault"):
        path = getattr(args, name)
        print(f"{name}: sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
    run_case(args, "smoke", args.init_smoke, b"ext4 batch sync and namespace smoke passed", interrupted)
    run_case(args, "idle", args.init_idle, b"EXT4_IDLE_READY", interrupted)
    run_case(args, "fault", args.init_fault, b"EXT4_STICKY_EIO_PASS", interrupted)
    check_interrupted(interrupted)
    print(f"Images and logs retained in {args.work}; run the offline checks described above.")


def run_with_interrupt_policy() -> None:
    interrupted: list[int] = []

    # Deferring interruption keeps spawn and process-group cleanup indivisible.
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
        except GuestExited as error:
            if not interrupted:
                print(error, file=sys.stderr, flush=True)
                if error.status < 0:
                    signum = -error.status
                    if signum not in (signal.SIGKILL, signal.SIGSTOP):
                        signal.signal(signum, signal.SIG_DFL)
                    os.kill(os.getpid(), signum)
                    os._exit(128 + signum)
                raise SystemExit(error.status or 1)
        except BaseException as error:
            if not interrupted:
                raise
            print(f"interrupted during cleanup: {error}", file=sys.stderr, flush=True)
        if interrupted:
            signum = interrupted[0]
            print("interrupted; guest stopped and partial images retained", file=sys.stderr, flush=True)
            signal.signal(signum, signal.SIG_DFL)
            os.kill(os.getpid(), signum)
            os._exit(128 + signum)
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)


if __name__ == "__main__":
    run_with_interrupt_policy()
