# SPDX-License-Identifier: MPL-2.0
import argparse
import json
import os
import signal
import socket
import stat
import sys
import tempfile
import threading
from collections.abc import Callable
from pathlib import Path
from types import FrameType
from typing import BinaryIO

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from qualcore.initramfs import CpioEntry, newc_archive
from qualcore.qemu import QEMU_ACCEL_ARGS, VmExclusion
from qualcore.supervisor import Supervisor


def run_with_interrupt_policy(operation: Callable[[], int]) -> int:
    terminating_signals: list[int] = []

    def interrupt(signum: int, frame: FrameType | None) -> None:
        terminating_signals.append(signum)
        raise KeyboardInterrupt

    signals = (signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT)
    previous = {signum: signal.signal(signum, interrupt) for signum in signals}
    try:
        return operation()
    except KeyboardInterrupt:
        signum = terminating_signals[0] if terminating_signals else signal.SIGINT
        print("interrupted; temporary files removed and a rerun starts fresh", file=sys.stderr, flush=True)
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)
        return 128 + signum
    finally:
        for signum, handler in previous.items():
            signal.signal(signum, handler)


def receive_qmp(stream: BinaryIO) -> dict:
    line = stream.readline(65537)
    if not line.endswith(b"\n") or len(line) > 65536:
        raise RuntimeError("missing or oversized QMP message")
    message = json.loads(line)
    if not isinstance(message, dict):
        raise RuntimeError("QMP message is not an object")
    return message


def qmp(stream: BinaryIO, command: str, arguments: dict | None = None) -> None:
    request = {"execute": command, "id": command}
    if arguments is not None:
        request["arguments"] = arguments
    stream.write(json.dumps(request).encode() + b"\n")
    for _ in range(32):
        result = receive_qmp(stream)
        if "event" in result:
            continue
        if result.get("id") != command or "return" not in result:
            raise RuntimeError(f"QMP {command}: {result}")
        return
    raise RuntimeError(f"QMP {command}: event limit exceeded")


def inject_input(endpoint: Path, device: str, pressed: bool) -> None:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(3)
        client.connect(str(endpoint))
        with client.makefile("rwb", buffering=0) as stream:
            if "QMP" not in receive_qmp(stream):
                raise RuntimeError("QMP greeting missing")
            qmp(stream, "qmp_capabilities")
            if device == "keyboard":
                events = [{"type": "key", "data": {"down": pressed, "key": {"type": "qcode", "data": "a"}}}]
            else:
                events = [{"type": "rel", "data": {"axis": "x", "value": 3}},
                          {"type": "btn", "data": {"down": pressed, "button": "left"}}]
            qmp(stream, "input-send-event", {"events": events})


def run(kernel: Path, initramfs: Path, endpoint: Path, backend: str, device: str) -> None:
    command = ["qemu-system-x86_64", *QEMU_ACCEL_ARGS, "-display", "none", "-monitor", "none",
               "-nic", "none", "-serial", "stdio",
               "-device", f"virtio-{device}-pci,disable-legacy=on",
               "-qmp", f"unix:{endpoint},server=on,wait=off", "-kernel", str(kernel),
               "-initrd", str(initramfs), "-append",
               "console=ttyS0 earlycon loglevel=error panic=-1" if backend == "asterinas" else "console=ttyS0 panic=-1"]
    pending = b""
    stages: list[bytes] = []
    complete = threading.Event()
    errors: list[str] = []

    def collect(stream: str, data: bytes) -> str | None:
        nonlocal pending
        if stream != "stdout":
            return None
        try:
            pending += data
            if len(pending) > 65536 and b"\n" not in pending:
                raise RuntimeError("guest emitted an oversized line")
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                if len(line) > 65536:
                    raise RuntimeError("guest emitted an oversized line")
                line = line.rstrip(b"\r")
                print(f"{backend}: {line.decode(errors='replace')}", flush=True)
                if line.startswith(b"FAIL "):
                    raise RuntimeError(line.decode(errors="replace"))
                if line in (b"READY PRESS", b"READY RELEASE"):
                    if len(stages) >= 2 or line != (b"READY PRESS", b"READY RELEASE")[len(stages)]:
                        raise RuntimeError("guest stages out of order")
                    stages.append(line)
                    inject_input(endpoint, device, line == b"READY PRESS")
                if line == b"DONE":
                    if len(stages) != 2:
                        raise RuntimeError("guest skipped input stages")
                    complete.set()
        except (OSError, RuntimeError, ValueError) as error:
            errors.append(str(error))
            return "hang"
        return None

    result = Supervisor().run(command, timeout=60, output_budget=2 * 1024 * 1024,
                              event_hook=collect, should_cut_power=complete.is_set)
    if not complete.is_set() or result.outcome != "power-cut" or result.teardown_state != "verified-empty" or result.output_truncated:
        detail = "; ".join(errors + result.teardown_details + result.hook_errors + result.reader_errors)
        raise RuntimeError(f"{backend} guest failed: {result.outcome}, exit={result.exit_code}, {detail}; "
                           f"stderr={result.stderr.decode(errors='replace')}; "
                           f"stdout tail={result.stdout[-4096:].decode(errors='replace')}")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Compare QMP-injected keyboard events and key state on Linux and Asterinas.",
        epilog="SIGINT, SIGTERM, SIGHUP and SIGQUIT stop the guest, release the VM lock and remove temporary files.",
    )
    parser.add_argument("--probe", type=Path, required=True, help="static x86-64 keyboard guest binary")
    parser.add_argument("--linux", type=Path, required=True, help="pinned Linux kernel")
    parser.add_argument("--asterinas", type=Path, required=True, help="candidate Asterinas PVH kernel")
    parser.add_argument("--vm-lock", type=Path, required=True, help="shared qualification VM lock")
    parser.add_argument("--scratch", type=Path, required=True, help="short directory for QMP sockets")
    parser.add_argument("--device", choices=("keyboard", "mouse"), default="keyboard",
                        help="QMP input device (default: keyboard)")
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
                run(kernel.resolve(), initramfs.resolve(), root / f"qmp-{backend}", backend, args.device)
    return 0


def cli() -> int:
    try:
        return main()
    except (OSError, RuntimeError, ValueError) as error:
        print(f"keyboard qualification: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(run_with_interrupt_policy(cli))
