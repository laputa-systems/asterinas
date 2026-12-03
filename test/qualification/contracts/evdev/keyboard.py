# SPDX-License-Identifier: MPL-2.0
import argparse
import json
import os
import select
import socket
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from qualcore.initramfs import CpioEntry, newc_archive
from qualcore.qemu import QEMU_ACCEL_ARGS, VmExclusion


def qmp(stream, command, arguments=None):
    request = {"execute": command, "id": command}
    if arguments is not None:
        request["arguments"] = arguments
    stream.write(json.dumps(request).encode() + b"\n")
    while True:
        result = json.loads(stream.readline())
        if "event" in result:
            continue
        if result.get("id") != command or "return" not in result:
            raise RuntimeError(f"QMP {command}: {result}")
        return


def run(kernel, initramfs, endpoint, backend):
    command = ["qemu-system-x86_64", *QEMU_ACCEL_ARGS, "-display", "none", "-monitor", "none",
               "-nic", "none", "-serial", "stdio",
               "-device", "virtio-keyboard-pci,disable-legacy=on",
               "-qmp", f"unix:{endpoint},server=on,wait=off", "-kernel", str(kernel),
               "-initrd", str(initramfs), "-append",
               "console=ttyS0 earlycon loglevel=error panic=-1" if backend == "asterinas" else "console=ttyS0 panic=-1"]
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as guest:
        try:
            deadline = time.monotonic() + 60
            while not endpoint.exists():
                if guest.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("QMP socket unavailable")
                time.sleep(0.05)
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                client.settimeout(3)
                client.connect(str(endpoint))
                with client.makefile("rwb", buffering=0) as stream:
                    if "QMP" not in json.loads(stream.readline()):
                        raise RuntimeError("QMP greeting missing")
                    qmp(stream, "qmp_capabilities")
                    pending = b""
                    stages = []
                    while time.monotonic() < deadline:
                        if not select.select([guest.stdout], [], [], 1)[0]:
                            if guest.poll() is not None:
                                break
                            continue
                        data = os.read(guest.stdout.fileno(), 4096)
                        if not data:
                            break
                        pending += data
                        while b"\n" in pending:
                            line, pending = pending.split(b"\n", 1)
                            line = line.rstrip(b"\r")
                            print(f"{backend}: {line.decode(errors='replace')}", flush=True)
                            if line.startswith(b"FAIL "):
                                raise RuntimeError(line.decode())
                            if line in (b"READY PRESS", b"READY RELEASE"):
                                expected = [b"READY PRESS", b"READY RELEASE"][len(stages)]
                                if line != expected:
                                    raise RuntimeError("guest stages out of order")
                                stages.append(line)
                                qmp(stream, "input-send-event", {"events": [{"type": "key", "data": {
                                    "down": line == b"READY PRESS", "key": {"type": "qcode", "data": "a"}}}]})
                            if line == b"DONE":
                                if len(stages) != 2:
                                    raise RuntimeError("guest skipped input stages")
                                return
            raise RuntimeError(f"guest did not complete (qemu status {guest.poll()})")
        finally:
            guest.terminate()
            try:
                guest.wait(timeout=5)
            except subprocess.TimeoutExpired:
                guest.kill()
                guest.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--probe", type=Path, required=True)
    parser.add_argument("--linux", type=Path, required=True)
    parser.add_argument("--asterinas", type=Path, required=True)
    parser.add_argument("--vm-lock", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    args = parser.parse_args()
    entries = [CpioEntry("dev", stat.S_IFDIR | 0o755),
               CpioEntry("dev/console", stat.S_IFCHR | 0o600, device=(5, 1)),
               CpioEntry("init", stat.S_IFREG | 0o755, args.probe.read_bytes())]
    with tempfile.TemporaryDirectory(dir=args.scratch, prefix="evdev-") as directory, \
         tempfile.NamedTemporaryFile(dir=args.probe.parent, prefix="evdev-initramfs-") as archive:
        root = Path(directory)
        initramfs = Path(archive.name)
        initramfs.write_bytes(newc_archive(entries))
        with VmExclusion(args.vm_lock):
            for backend, kernel in (("linux", args.linux), ("asterinas", args.asterinas)):
                run(kernel.resolve(), initramfs.resolve(), root / f"qmp-{backend}", backend)


if __name__ == "__main__":
    main()
