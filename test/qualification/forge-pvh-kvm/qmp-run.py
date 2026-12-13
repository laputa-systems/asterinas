import json
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

USAGE = "usage: qmp-run.py OUT_PREFIX TIMEOUT_SECONDS QEMU [ARG...]"


def connect(path: Path, deadline: float) -> socket.socket:
    while True:
        client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            client.connect(str(path))
            return client
        except (FileNotFoundError, ConnectionRefusedError):
            client.close()
            if time.monotonic() > deadline:
                raise
            time.sleep(0.05)


class Monitor:
    def __init__(self, client: socket.socket) -> None:
        self.client = client
        self.stream = client.makefile("rwb", buffering=0)
        self.events: list[dict[str, object]] = []

    def message(self) -> dict[str, object] | None:
        line = self.stream.readline()
        return json.loads(line) if line else None

    def command(self, name: str) -> object:
        self.stream.write(json.dumps({"execute": name}).encode() + b"\n")
        while True:
            reply = self.message()
            if reply is None:
                raise RuntimeError(f"QMP closed during {name}")
            if "event" in reply:
                self.events.append(reply)
            elif "error" in reply:
                raise RuntimeError(f"QMP {name}: {reply['error']}")
            elif "return" in reply:
                return reply["return"]


def terminate(signum: int, _frame: object) -> None:
    raise SystemExit(128 + signum)


def main() -> int:
    signal.signal(signal.SIGTERM, terminate)
    if len(sys.argv) < 4:
        print(USAGE, file=sys.stderr)
        return 2
    prefix = Path(sys.argv[1])
    timeout = float(sys.argv[2])
    qemu = sys.argv[3:]
    if "-accel" not in qemu or qemu[qemu.index("-accel") + 1] != "kvm" or qemu.count("-accel") != 1:
        print("refusing: exactly one explicit -accel kvm is required", file=sys.stderr)
        return 2
    record: dict[str, object] = {"argv": qemu}
    with tempfile.TemporaryDirectory(prefix="kq-") as private:
        sock = Path(private) / "qmp"
        argv = [*qemu, "-S", "-qmp", f"unix:{sock},server=on,wait=off"]
        with open(f"{prefix}.serial", "wb") as serial, open(f"{prefix}.qemu-stderr", "wb") as stderr:
            started = time.monotonic()
            process = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=serial, stderr=stderr)
            try:
                monitor = Monitor(connect(sock, started + 15))
                record["greeting"] = monitor.message()
                monitor.command("qmp_capabilities")
                kvm = monitor.command("query-kvm")
                record["query_kvm"] = kvm
                record["status_before_cont"] = monitor.command("query-status")
                if kvm != {"enabled": True, "present": True}:
                    process.kill()
                    process.wait()
                    record["verdict"] = "kvm-not-active"
                    return finish(prefix, record, 3)
                monitor.command("cont")
                deadline = started + timeout
                while True:
                    monitor.client.settimeout(max(0.1, deadline - time.monotonic()))
                    event = monitor.message()
                    if event is None:
                        break
                    monitor.events.append(event)
                record["events"] = monitor.events
                record["qemu_exit"] = process.wait(timeout=max(1.0, deadline - time.monotonic()))
                record["timed_out"] = False
            except (subprocess.TimeoutExpired, TimeoutError):
                record["events"] = monitor.events
                process.kill()
                record["qemu_exit"] = process.wait()
                record["timed_out"] = True
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
            record["seconds"] = round(time.monotonic() - started, 3)
    return finish(prefix, record, 4 if record["timed_out"] else 0)


def finish(prefix: Path, record: dict[str, object], status: int) -> int:
    Path(f"{prefix}.qmp.json").write_text(json.dumps(record, indent=1, sort_keys=True) + "\n")
    Path(f"{prefix}.exit").write_text(f"{record.get('qemu_exit')}\n")
    return status


if __name__ == "__main__":
    raise SystemExit(main())