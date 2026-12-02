import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from qualcore.lock import (
    LOCK_PATH,
    _load_selection,
    _selection_lock,
    harness_file_paths,
    harness_lock,
)
from qualcore.util import read_json_file, sha256_bytes

REPO = Path(__file__).resolve().parents[3]
SCRATCH = REPO / ".work/tmp"


class CorpusBindingTests(unittest.TestCase):
    def setUp(self) -> None:
        SCRATCH.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(self.temporary.cleanup)
        self.repo = Path(self.temporary.name)
        paths = set(harness_file_paths(REPO))
        paths.update(
            {
                "DOCKER_IMAGE_VERSION",
                "test/qualification/contracts/conformance/corpus.json",
                "test/qualification/profiles/corpus-smoke.json",
            }
        )
        for relative in sorted(paths):
            destination = self.repo / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(REPO / relative, destination)

        policy = read_json_file(REPO / LOCK_PATH)
        selection = _load_selection(self.repo, "corpus-smoke")
        policy["harness"]["files"] = harness_lock(self.repo)["files"]
        policy["selections"]["corpus-smoke"] = _selection_lock(selection)
        lock_path = self.repo / LOCK_PATH
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        lock_path.write_text(json.dumps(policy, sort_keys=True, indent=2) + "\n", encoding="utf-8")

    def run_controls(self) -> subprocess.CompletedProcess[str]:
        command = "\n".join(
            (
                "from pathlib import Path",
                "from unittest.mock import patch",
                "from qualcore.corpus import run_corpus_controls",
                "with patch(\"qualcore.lock.repository_provenance\", return_value={\"asterinas_commit\": \"fixture\", \"dirty_diff_sha256\": \""
                + "0" * 64
                + "\"}):",
                "    raise SystemExit(run_corpus_controls(Path.cwd()))",
            )
        )
        environment = dict(os.environ, PYTHONPATH=str(self.repo / "test/qualification"))
        return subprocess.run(
            [sys.executable, "-c", command], cwd=self.repo, env=environment,
            check=False, capture_output=True, text=True, timeout=30,
        )

    def test_effective_lock_records_pinned_selection_and_sources(self) -> None:
        run = self.run_controls()
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        report_paths = list((self.repo / "target/qualification").glob("*/report.json"))
        self.assertEqual(len(report_paths), 1)
        report = read_json_file(report_paths[0])
        effective_path = report_paths[0].parent / "inputs/effective-inputs.lock.json"
        effective_bytes = effective_path.read_bytes()
        effective = json.loads(effective_bytes)
        self.assertTrue(report["passed"])
        self.assertEqual(report["executed"], 30)
        self.assertEqual(report["effective_lock_sha256"], sha256_bytes(effective_bytes))
        self.assertEqual(effective["selection"]["case_ids"], report["selected"])
        self.assertEqual(effective["input_hashes"], report["input_hashes"])
        self.assertIn("test/qualification/registry/registry.py", report["input_hashes"])
        self.assertIn("test/qualification/tests/test_corpus.py", report["input_hashes"])

    def test_stale_control_source_is_rejected(self) -> None:
        source = self.repo / "test/qualification/tests/test_corpus.py"
        source.write_text(source.read_text(encoding="utf-8") + "\nchanged = True\n", encoding="utf-8")
        run = self.run_controls()
        self.assertEqual(run.returncode, 1)
        self.assertIn("hash drift", run.stderr)
        self.assertFalse((self.repo / "target/qualification").exists())


if __name__ == "__main__":
    unittest.main()
