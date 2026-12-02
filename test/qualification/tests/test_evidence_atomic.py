import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from qualcore.evidence import EvidenceBundle


class EvidenceAtomicTest(unittest.TestCase):
    def setUp(self):
        scratch = Path(__file__).resolve().parents[3] / ".work/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(self.temp.cleanup)
        root = Path(self.temp.name)
        self.bundle = EvidenceBundle.create(root / "runs", "test")
        self.source = root / "source"
        self.source.write_bytes(b"new content")
        self.bundle.register_artifact("item", b"old content")

    def assert_consistent(self):
        persisted = json.loads(self.bundle.registry_path.read_text())["artifacts"]
        self.assertEqual(self.bundle.registry, persisted)
        self.assertEqual(self.bundle.validate_artifacts(), [])
        self.assertFalse(any(path.name.endswith(".previous") for path in self.bundle.artifacts_dir.iterdir()))

    def test_artifact_directory_fsync_failure_after_replace(self):
        for method in ("file", "bytes"):
            with self.subTest(method=method):
                original_fsync = os.fsync
                failed = False
                directory = self.bundle.artifacts_dir.stat()
                def fsync(fd):
                    nonlocal failed
                    entry = os.fstat(fd)
                    if not failed and stat.S_ISDIR(entry.st_mode) and (entry.st_dev, entry.st_ino) == (directory.st_dev, directory.st_ino):
                        failed = True
                        raise OSError("injected artifact directory fsync failure")
                    return original_fsync(fd)
                with patch("qualcore.evidence.os.fsync", side_effect=fsync):
                    with self.assertRaises(OSError):
                        if method == "file":
                            self.bundle.register_file("item", self.source)
                        else:
                            self.bundle.register_artifact("item", b"new content")
                self.assertTrue(failed)
                self.assert_consistent()
                self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"old content")

    def test_registry_write_failure_preserves_consistency(self):
        original_replace = os.replace
        def replace(source, destination):
            if Path(destination) == self.bundle.registry_path:
                raise OSError("injected registry write failure")
            return original_replace(source, destination)
        with patch("qualcore.evidence.os.replace", side_effect=replace):
            with self.assertRaises(OSError):
                self.bundle.register_file("item", self.source)
        self.assert_consistent()
        self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"old content")

    def test_new_artifact_failure_removes_unregistered_file(self):
        original_replace = os.replace
        def replace(source, destination):
            if Path(destination) == self.bundle.registry_path:
                raise OSError("injected registry write failure")
            return original_replace(source, destination)
        with patch("qualcore.evidence.os.replace", side_effect=replace):
            with self.assertRaises(OSError):
                self.bundle.register_artifact("new", b"new content")
        self.assertFalse((self.bundle.artifacts_dir / "new").exists())
        self.assertNotIn("new", self.bundle.registry)
        self.assert_consistent()

    def test_overwrites_remain_readable(self):
        self.bundle.register_artifact("item", b"updated")
        self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"updated")
        self.bundle.register_file("item", self.source)
        self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"new content")
        self.assert_consistent()

    def test_no_hardlink_fallback_restores_old_artifact(self):
        import errno
        with patch("qualcore.evidence.os.link", side_effect=OSError(errno.ENOTSUP, "no links")), patch.object(self.bundle, "_save_registry", side_effect=OSError("registry failure")):
            with self.assertRaises(OSError):
                self.bundle.register_file("item", self.source)
        self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"old content")
        self.assert_consistent()

    def test_registry_fsync_failure_after_registry_replace_is_consistent(self):
        original_fsync = os.fsync
        root = self.bundle.root.stat()
        def fsync(fd):
            entry = os.fstat(fd)
            if stat.S_ISDIR(entry.st_mode) and (entry.st_dev, entry.st_ino) == (root.st_dev, root.st_ino):
                raise OSError("injected registry directory fsync failure")
            return original_fsync(fd)
        with patch("qualcore.evidence.os.fsync", side_effect=fsync):
            with self.assertRaises(OSError):
                self.bundle.register_artifact("item", b"new content")
        self.assert_consistent()
        self.assertEqual((self.bundle.artifacts_dir / "item").read_bytes(), b"new content")


if __name__ == "__main__":
    unittest.main()
