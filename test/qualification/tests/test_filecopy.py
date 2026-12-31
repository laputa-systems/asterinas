import errno
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from qualcore.evidence import EvidenceBundle
from qualcore.filecopy import copy_file


class FileCopyTest(unittest.TestCase):
    def setUp(self):
        root = Path(__file__).resolve().parents[3] / ".work/tmp"
        root.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=root)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.source = self.root / "source"
        self.source.write_bytes(b"a" * (1024 * 1024 + 1))
        self.source.chmod(0o400)

    def test_copy_is_independent_and_mode_matches_copyfile(self):
        expected = self.root / "expected"
        actual = self.root / "actual"
        shutil.copyfile(self.source, expected)
        copy_file(self.source, actual)
        self.assertEqual(actual.read_bytes(), self.source.read_bytes())
        self.assertEqual(stat.S_IMODE(actual.stat().st_mode), stat.S_IMODE(expected.stat().st_mode))
        with actual.open("r+b") as stream:
            stream.write(b"b")
        self.assertEqual(self.source.read_bytes()[0:1], b"a")
        self.source.chmod(0o600)
        with self.source.open("r+b") as stream:
            stream.seek(1)
            stream.write(b"c")
        self.assertEqual(actual.read_bytes()[:2], b"ba")

    def test_zeroes_become_holes(self):
        size = 16 * 1024 * 1024
        data = bytes(1024 * 1024) + b"data" + bytes(size)
        self.source.chmod(0o600)
        self.source.write_bytes(data)
        copy = self.root / "copy"
        for old in (b"", b"o" * (2 * size)):
            copy.write_bytes(old)
            with patch("qualcore.filecopy._can_clone", return_value=False):
                copy_file(self.source, copy)
            self.assertEqual(copy.read_bytes(), data)
            self.assertLess(copy.stat().st_blocks * 512, 1024 * 1024)

    def test_symlink_source_is_followed(self):
        link = self.root / "source-link"
        link.symlink_to(self.source)
        destination = self.root / "copied-link"
        copy_file(link, destination)
        self.assertFalse(destination.is_symlink())
        self.assertEqual(destination.read_bytes(), self.source.read_bytes())

    def test_non_utf8_paths(self):
        source = self.root / os.fsdecode(b"source-\xff")
        try:
            source.write_bytes(b"x" * (1024 * 1024))
        except OSError as error:
            if error.errno == errno.EILSEQ:
                self.skipTest("filesystem rejects non-UTF-8 names")
            raise
        destination = self.root / os.fsdecode(b"destination-\xfe")
        copy_file(source, destination)
        self.assertEqual(destination.read_bytes(), source.read_bytes())

    def test_existing_and_symlink_destinations_keep_copyfile_behavior(self):
        destination = self.root / "destination"
        destination.write_bytes(b"old")
        destination.chmod(0o600)
        link = self.root / "link"
        link.symlink_to(destination)
        copy_file(self.source, link)
        self.assertTrue(link.is_symlink())
        self.assertEqual(destination.read_bytes(), self.source.read_bytes())
        self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o600)

    def test_clone_unavailable_falls_back_and_other_errors_fail(self):
        with patch("qualcore.filecopy._can_clone", return_value=False), patch("qualcore.filecopy._clone") as no_clone:
            copy_file(self.source, self.root / "portable")
        no_clone.assert_not_called()
        self.assertEqual((self.root / "portable").read_bytes(), self.source.read_bytes())
        with patch("qualcore.filecopy._clone", side_effect=OSError(errno.EXDEV, "cross-device")), patch("qualcore.filecopy._can_clone", return_value=True), patch("qualcore.filecopy._same_xattrs", return_value=True):
            copy_file(self.source, self.root / "fallback")
        self.assertEqual((self.root / "fallback").read_bytes(), self.source.read_bytes())
        with patch("qualcore.filecopy._clone", side_effect=OSError(errno.EIO, "I/O failure")), patch("qualcore.filecopy._can_clone", return_value=True), patch("qualcore.filecopy._same_xattrs", return_value=True):
            with self.assertRaises(OSError):
                copy_file(self.source, self.root / "failed")
        self.assertFalse((self.root / "failed").exists())
        self.assertFalse(any(p.name.startswith(".clone-") for p in self.root.iterdir()))
        with patch("qualcore.filecopy._can_clone", return_value=True), patch("qualcore.filecopy._same_xattrs", return_value=False), patch("qualcore.filecopy._clone", side_effect=shutil.copyfile) as clone:
            copy_file(self.source, self.root / "different-xattrs")
        clone.assert_called_once()
        self.assertEqual((self.root / "different-xattrs").read_bytes(), self.source.read_bytes())

    @unittest.skipUnless(sys.platform == "darwin", "macOS extended attributes")
    def test_extra_source_attribute_is_not_copied(self):
        self.source.chmod(0o600)
        subprocess.run(["xattr", "-w", "user.qualtest", "value", str(self.source)], check=True)
        expected = self.root / "xattr-expected"
        actual = self.root / "xattr-actual"
        shutil.copyfile(self.source, expected)
        copy_file(self.source, actual)
        from qualcore.filecopy import _xattrs
        self.assertEqual(_xattrs(actual), _xattrs(expected))
        self.assertEqual(actual.read_bytes(), self.source.read_bytes())

    def test_evidence_file_snapshot_and_atomic_failure(self):
        bundle = EvidenceBundle.create(self.root / "runs", "test")
        entry = bundle.register_file("image", self.source)
        self.assertEqual(entry["size"], self.source.stat().st_size)
        self.assertEqual(bundle.validate_artifacts(), [])
        self.source.chmod(0o600)
        self.source.write_bytes(b"changed")
        self.assertEqual(bundle.validate_artifacts(), [])
        with patch("qualcore.evidence.copy_file", side_effect=shutil.copyfile), patch("qualcore.evidence.os.replace", side_effect=OSError("replace failure")):
            with self.assertRaises(OSError):
                bundle.register_file("image", self.source)
        self.assertEqual(bundle.validate_artifacts(), [])
        self.assertFalse(any(p.name.endswith(".tmp") for p in bundle.artifacts_dir.iterdir()))


if __name__ == "__main__":
    unittest.main()
