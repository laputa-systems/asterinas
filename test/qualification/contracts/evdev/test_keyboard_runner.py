# SPDX-License-Identifier: MPL-2.0
import fcntl
import importlib.util
import os
import select
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from pathlib import Path


RUNNER = Path(__file__).with_name("keyboard.py")
HELPER = r'''
import importlib.util
import os
import signal
import sys
from pathlib import Path

spec = importlib.util.spec_from_file_location("keyboard", sys.argv[1])
keyboard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(keyboard)
signal.signal(signal.SIGINT, signal.default_int_handler)

def run():
    with keyboard.VmExclusion(Path(sys.argv[2])):
        keyboard.Supervisor().run(
            [sys.executable, "-u", "-c", "import os,signal; print(os.getpid(), flush=True); signal.pause()"],
            timeout=30,
            event_hook=lambda stream, data: print(data.decode(), end="", flush=True),
        )
    return 0

keyboard.run_with_interrupt_policy(run)
'''


FAKE_QEMU = r"""
import json
import os
import signal
import socket
import sys

endpoint = sys.argv[sys.argv.index("-qmp") + 1].split(":", 1)[1].split(",", 1)[0]
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
    listener.bind(endpoint)
    listener.listen(1)
    for down, marker in ((True, "READY PRESS"), (False, "READY RELEASE")):
        print(marker, flush=True)
        with listener.accept()[0] as client, client.makefile("rwb", buffering=0) as stream:
            stream.write(b'{"QMP":{}}\n')
            capability = json.loads(stream.readline())
            assert capability["execute"] == "qmp_capabilities"
            stream.write(b'{"return":{},"id":"qmp_capabilities"}\n')
            event = json.loads(stream.readline())
            assert event["execute"] == "input-send-event"
            assert event["arguments"]["events"][0]["data"]["down"] is down
            stream.write(b'{"return":{},"id":"input-send-event"}\n')
    print("DONE", flush=True)
    signal.pause()
"""


class KeyboardRunnerSignals(unittest.TestCase):
    def test_supervised_qmp_handshake_and_teardown(self):
        spec = importlib.util.spec_from_file_location("keyboard", RUNNER)
        keyboard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(keyboard)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            qemu = root / "qemu-system-x86_64"
            qemu.write_text(f"#!{sys.executable}\n" + FAKE_QEMU)
            qemu.chmod(0o755)
            with patch.dict(os.environ, {"PATH": directory + os.pathsep + os.environ["PATH"]}):
                keyboard.run(root / "kernel", root / "initramfs", root / "qmp", "linux", "keyboard")

    def test_previous_signal_handlers_are_restored(self):
        spec = importlib.util.spec_from_file_location("keyboard", RUNNER)
        keyboard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(keyboard)
        signals = (signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT)
        previous = {signum: signal.getsignal(signum) for signum in signals}
        self.assertEqual(keyboard.run_with_interrupt_policy(lambda: 17), 17)
        self.assertEqual({signum: signal.getsignal(signum) for signum in signals}, previous)

    def test_interrupt_terminates_child_and_releases_vm_lock(self):
        with tempfile.TemporaryDirectory() as directory:
            lock = Path(os.environ.get("LC48_TEST_VM_LOCK", str(Path(directory) / "vm.lock")))
            for signum in (signal.SIGINT, signal.SIGTERM):
                with self.subTest(signal=signum):
                    process = subprocess.Popen(
                        [sys.executable, "-u", "-c", HELPER, str(RUNNER), str(lock)],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        start_new_session=True,
                    )
                    try:
                        ready, _, _ = select.select([process.stdout], [], [], 900 if "LC48_TEST_VM_LOCK" in os.environ else 30)
                        self.assertTrue(ready, "supervised child did not start")
                        child_pid = int(process.stdout.readline())
                        os.kill(process.pid, signum)
                        _, stderr = process.communicate(timeout=10)
                        self.assertEqual(process.returncode, -signum, stderr.decode())
                        self.assertIn(b"interrupted", stderr)
                        with self.assertRaises(ProcessLookupError):
                            os.kill(child_pid, 0)
                        with lock.open("a+b") as lock_file:
                            fcntl.flock(lock_file, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    finally:
                        if process.poll() is None:
                            os.killpg(process.pid, signal.SIGKILL)
                            process.communicate()


if __name__ == "__main__":
    unittest.main()
