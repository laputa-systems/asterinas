# SPDX-License-Identifier: MPL-2.0

import contextlib
import importlib.util
import io
import os
from pathlib import Path
import selectors
import signal
import subprocess
import sys
import tempfile
import unittest

from qualcore.lock import _selection_lock
from qualcore.manifest import load_case_index, load_profile
from qualcore.runner import run_selfcheck

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("xfs_rw_refusal", ROOT / "check-xfs-read-write-refusal.py")
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


class ReadWriteRefusalSelectionTests(unittest.TestCase):
    def test_termination_stops_the_bounded_preflight_child(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            executable = root / "git"
            marker = root / "started"
            os.mkfifo(marker)
            reader = os.open(marker, os.O_RDWR | os.O_NONBLOCK)
            executable.write_text('#!/bin/sh\nprintf "%s" "$$" > "$XFS_TEST_MARKER"\nexec sleep 30\n')
            executable.chmod(0o755)
            qualified = root / "qualified"
            bundle = qualified / "target/qualification/bundle"
            bundle.mkdir(parents=True)
            env = os.environ | {"PATH": str(root) + os.pathsep + os.environ["PATH"], "XFS_TEST_MARKER": str(marker)}
            process = subprocess.Popen([sys.executable, str(ROOT / "check-xfs-read-write-refusal.py"),
                str(qualified), str(bundle), str(ROOT.parents[1] / "target/qualification/unused-signal-test")],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                with selectors.DefaultSelector() as selector:
                    selector.register(reader, selectors.EVENT_READ)
                    self.assertTrue(selector.select(timeout=10), "preflight child did not start")
                child_pid = int(os.read(reader, 32))
                process.send_signal(signal.SIGTERM)
                _, stderr = process.communicate(timeout=10)
                self.assertEqual(process.returncode, -signal.SIGTERM)
                self.assertIn(b"partial evidence", stderr)
                with self.assertRaises(ProcessLookupError):
                    os.kill(child_pid, 0)
            finally:
                os.close(reader)
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)

    def test_paired_runner_refuses_candidate_only_case(self):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(run_selfcheck(ROOT.parents[1], "xfs-read-write-refusal", "asterinas"), 2)

    def test_locked_selection_rejects_drift_and_requires_d5_exclusion(self):
        cases = load_case_index(sorted((ROOT / "contracts").glob("*/*.json")))
        selection = load_profile("xfs-read-write-refusal", ROOT / "profiles", cases)
        lock = {
            "selections": {
                "xfs-policy": _selection_lock(load_profile("xfs-policy", ROOT / "profiles", cases)),
                selection.profile_name: _selection_lock(selection),
            },
            "harness": {"files": {"test/qualification/check-xfs-read-write-refusal.py": "driver"}},
        }
        driver.validate_selection(lock, selection, "driver")
        with self.assertRaisesRegex(RuntimeError, "driver differs"):
            driver.validate_selection(lock, selection, "other")
        exclusion = lock["selections"]["xfs-policy"]["excluded"][0]
        reason = exclusion["reason"]
        exclusion["reason"] = "unavailable fixture"
        with self.assertRaisesRegex(RuntimeError, "D5 exclusion"):
            driver.validate_selection(lock, selection, "driver")
        exclusion["reason"] = reason
        lock["selections"][selection.profile_name]["payload_hash"] = "changed"
        with self.assertRaisesRegex(RuntimeError, "selection differs"):
            driver.validate_selection(lock, selection, "driver")
        lock["selections"]["xfs-policy"]["excluded"] = []
        with self.assertRaisesRegex(RuntimeError, "D5 exclusion"):
            driver.validate_selection(lock, selection, "driver")


if __name__ == "__main__":
    unittest.main()
