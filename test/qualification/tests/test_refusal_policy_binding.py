# SPDX-License-Identifier: MPL-2.0

import json
from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

from qualcore.lock import (
    LOCK_PATH, LockError, asterinas_source_tree_hash, repository_provenance,
    require_current_policy, verify_paired_policy,
)
from qualcore.util import sha256_bytes


class RefusalPolicyBindingTests(unittest.TestCase):
    def test_both_drivers_reject_a_stale_copied_policy_before_boot(self):
        root_source = Path(__file__).resolve().parents[1]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo = root / "checkout"
            repo.mkdir()
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            (repo / "source.txt").write_text("source\n")
            subprocess.run(["git", "-C", str(repo), "add", "source.txt"], check=True)
            subprocess.run(["git", "-C", str(repo), "-c", "user.name=Fixture", "-c",
                            "user.email=fixture@example.invalid", "commit", "-qm", "fixture"], check=True)
            current = repo / LOCK_PATH
            current.parent.mkdir(parents=True)
            current.write_text('{"schema":1,"revision":"current"}')
            bundle = repo / "target/qualification/paired"
            inputs = bundle / "inputs"
            inputs.mkdir(parents=True)
            copied = b'{"schema":1,"revision":"stale"}'
            (inputs / "inputs.lock.json").write_bytes(copied)
            for name in ("asterinas-kernel", "initramfs.cpio", "probe-input.txt", "xfs-clean.xfs"):
                (inputs / name).write_bytes(name.encode())
            qemu = root / "qemu"
            qemu.write_bytes(b"unused")
            report = {"profile": "xfs-recovery", "candidate": "asterinas", "dispositions": {"PASS": 1},
                      "run_errors": [], "teardown_errors": [], "lock_hash": sha256_bytes(copied),
                      "input_hashes": {path.name: sha256_bytes(path.read_bytes()) for path in inputs.iterdir()},
                      "backend_identity": {"qemu_resolved_path": str(qemu), "qemu_sha256": sha256_bytes(b"unused")}}
            (bundle / "report.json").write_text(json.dumps(report))
            unlinked = repo / "test/qualification/replay-xfs-unlinked-refusal.py"
            shutil.copyfile(root_source / "replay-xfs-unlinked-refusal.py", unlinked)
            env = os.environ | {"PYTHONPATH": str(root_source)}
            for argv in (
                [str(unlinked), str(bundle), str(repo / "target/qualification/unlinked-output")],
                [str(root_source / "check-xfs-read-write-refusal.py"), str(repo), str(bundle),
                 str(root_source.parents[1] / "target/qualification/stale-policy-test")],
            ):
                result = subprocess.run([sys.executable, *argv], env=env, capture_output=True, text=True, timeout=15)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("current checkout policy", result.stderr)
            self.assertFalse((repo / "target/qualification/unlinked-output").exists())

    def test_rejects_stale_policy_and_changed_checkout_identity(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repo = root / "checkout"
            repo.mkdir()
            subprocess.run(["git", "init", "-q", str(repo)], check=True)
            (repo / "source.txt").write_text("original\n")
            subprocess.run(["git", "-C", str(repo), "add", "source.txt"], check=True)
            subprocess.run(["git", "-C", str(repo), "-c", "user.name=Fixture", "-c",
                            "user.email=fixture@example.invalid", "commit", "-qm", "fixture"], check=True)
            selection = {"manifest_hash": "manifest", "payload_hash": "payload", "case_ids": ["case"]}
            policy = {"schema": 1, "asterinas_build": {"source_tree_sha256": asterinas_source_tree_hash(repo)},
                      "selections": {"xfs-recovery": selection}}
            policy_bytes = json.dumps(policy).encode()
            current = repo / LOCK_PATH
            current.parent.mkdir(parents=True)
            current.write_bytes(policy_bytes)
            copied = root / "copied-policy.json"
            copied.write_bytes(policy_bytes)
            policy_hash = sha256_bytes(policy_bytes)
            report = {"lock_hash": policy_hash, "manifest_hash": "manifest", "payload_hash": "payload",
                      "input_hashes": {"inputs.lock.json": policy_hash}, "backend_identity": {"qemu": "pinned"}}
            effective = root / "effective.json"
            prior = {"policy_lock_sha256": policy_hash, "profile": "xfs-recovery",
                     "repository": repository_provenance(repo), "selection": selection,
                     "input_hashes": report["input_hashes"], "backend": report["backend_identity"],
                     "checked_inputs": []}

            def write_effective():
                data = json.dumps(prior).encode()
                effective.write_bytes(data)
                report["effective_lock_sha256"] = sha256_bytes(data)

            write_effective()
            verified = verify_paired_policy(repo, copied, report, effective)
            self.assertEqual(verified.lock_hash, policy_hash)
            require_current_policy(repo, copied, verified)

            copied.write_bytes(policy_bytes + b" ")
            with self.assertRaisesRegex(LockError, "current checkout policy"):
                verify_paired_policy(repo, copied, report, effective)
            copied.write_bytes(policy_bytes)
            current.write_bytes(policy_bytes + b" ")
            with self.assertRaisesRegex(LockError, "current checkout policy"):
                verify_paired_policy(repo, copied, report, effective)
            with self.assertRaisesRegex(LockError, "changed after verification"):
                require_current_policy(repo, copied, verified)
            current.write_bytes(policy_bytes)

            prior["repository"] = {"asterinas_commit": "wrong", "dirty_diff_sha256": "wrong"}
            write_effective()
            with self.assertRaisesRegex(LockError, "current checkout identity"):
                verify_paired_policy(repo, copied, report, effective)

            prior["repository"] = verified.repository
            write_effective()
            (repo / "source.txt").write_text("changed\n")
            with self.assertRaisesRegex(LockError, "current checkout identity"):
                verify_paired_policy(repo, copied, report, effective)
            with self.assertRaisesRegex(LockError, "checkout identity changed"):
                require_current_policy(repo, copied, verified)


if __name__ == "__main__":
    unittest.main()
