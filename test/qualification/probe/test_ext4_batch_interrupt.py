# SPDX-License-Identifier: MPL-2.0
"""End-to-end signal controls for the standalone batch guest runner."""

import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path


RUNNER = Path(__file__).with_name("run-ext4-batch-smoke.py")


def runner_command(root: Path, stub: Path, timeout: int) -> list[str]:
    fixture = root / "fixture"
    fixture.write_bytes(b"fixture")
    return [sys.executable, str(RUNNER), "--kernel", str(fixture), "--disk", str(fixture),
            "--init-smoke", str(fixture), "--init-idle", str(fixture), "--init-fault", str(fixture),
            "--work", str(root / "work"), "--qemu", str(stub), "--timeout", str(timeout)]


def process_running(pid: int) -> bool:
    result = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True)
    state = result.stdout.strip()
    return bool(state) and not state.startswith("Z")


class InterruptControl(unittest.TestCase):
    def test_pass_markers_stop_each_guest_and_return_success(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            stub = root / "qemu-stub"
            stub.write_text(
                f"#!{sys.executable}\n"
                "import time\n"
                "print('ext4 batch sync and namespace smoke passed', flush=True)\n"
                "print('EXT4_IDLE_READY', flush=True)\n"
                "print('EXT4_STICKY_EIO_PASS', flush=True)\n"
                "time.sleep(30)\n"
            )
            stub.chmod(0o755)
            command = runner_command(root, stub, 5)
            result = subprocess.run(command, capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr.decode(errors="replace"))
            for kind in ("smoke", "idle", "fault"):
                self.assertTrue((root / "work" / f"{kind}.log").is_file())

    def test_unexpected_guest_exit_preserves_status(self) -> None:
        for status in (0, 23):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                stub = root / "qemu-stub"
                stub.write_text(f"#!{sys.executable}\nimport sys\nsys.exit({status})\n")
                stub.chmod(0o755)
                command = runner_command(root, stub, 5)
                result = subprocess.run(command, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, status or 1, result.stderr.decode(errors="replace"))
                self.assertIn(f"guest exited with status {status}".encode(), result.stderr)

    def test_unexpected_guest_signal_preserves_status(self) -> None:
        for signum in (signal.SIGTERM, signal.SIGKILL):
            with self.subTest(signum=signum), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                stub = root / "qemu-stub"
                stub.write_text(f"#!{sys.executable}\nimport os\nos.kill(os.getpid(), {signum})\n")
                stub.chmod(0o755)
                command = runner_command(root, stub, 5)
                result = subprocess.run(command, capture_output=True, timeout=10)
                self.assertEqual(result.returncode, -signum, result.stderr.decode(errors="replace"))
                self.assertIn(f"guest exited with status {-signum}".encode(), result.stderr)

    def test_terminal_signal_stops_guest_and_process_group(self) -> None:
        for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT):
            with self.subTest(signum=signum), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                stub = root / "qemu-stub"
                stub.write_text(
                    f"#!{sys.executable}\n"
                    "import os, signal, time\n"
                    "from pathlib import Path\n"
                    f"root = Path({str(root)!r})\n"
                    "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                    "child = os.fork()\n"
                    "if child == 0:\n"
                    "    (root / 'grandchild').write_text(str(os.getpid()))\n"
                    "    while True: time.sleep(1)\n"
                    "(root / 'guest').write_text(str(os.getpid()))\n"
                    "while True: time.sleep(1)\n"
                )
                stub.chmod(0o755)
                command = runner_command(root, stub, 30)
                runner = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
                pids: list[int] = []
                try:
                    deadline = time.monotonic() + 10
                    while time.monotonic() < deadline:
                        if (root / "guest").exists() and (root / "grandchild").exists():
                            pids = [int((root / name).read_text()) for name in ("guest", "grandchild")]
                            break
                        self.assertIsNone(runner.poll(), "runner exited before the fake guest started")
                        time.sleep(0.01)
                    self.assertEqual(len(pids), 2, "fake guest did not start")
                    runner.send_signal(signum)
                    runner.send_signal(signum)
                    _, stderr = runner.communicate(timeout=5)
                    self.assertEqual(runner.returncode, -signum, stderr.decode(errors="replace"))
                    deadline = time.monotonic() + 3
                    while time.monotonic() < deadline and any(process_running(pid) for pid in pids):
                        time.sleep(0.02)
                    self.assertFalse(any(process_running(pid) for pid in pids), f"survivors: {pids}")
                finally:
                    if runner.poll() is None:
                        runner.kill()
                        runner.communicate(timeout=3)
                    for pid in pids:
                        if process_running(pid):
                            try:
                                os.kill(pid, signal.SIGKILL)
                            except ProcessLookupError:
                                pass


if __name__ == "__main__":
    unittest.main()
