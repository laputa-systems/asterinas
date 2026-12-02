import json
import tempfile
import unittest
from pathlib import Path

from qualcore.lock import LOCK_PATH, _probe_rebuild_required, _probe_modules, _sha256_file


class ProbeCacheTest(unittest.TestCase):
    def test_module_and_header_edits_invalidate_the_cached_binary(self):
        scratch = Path(__file__).resolve().parents[3] / ".work/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            repo = Path(temporary)
            probe = repo / "test/qualification/probe"
            probe.mkdir(parents=True)
            distro = repo / "distro"
            distro.mkdir()
            binary = repo / "binary"
            binary.write_bytes(b"compiled")
            for path in (probe / "probe.c", probe / "lifecycle.c", probe / "lifecycle.h",
                         probe / "default.nix", repo / "flake.lock", distro / "nixpkgs.nix",
                         repo / "rust-toolchain.toml"):
                path.write_text("original")
            unchanged = _sha256_file(probe / "default.nix")
            lock = {
                "probe": {"source_sha256": unchanged, "modules": _probe_modules(repo), "nix_sha256": unchanged,
                          "binary_sha256": _sha256_file(binary)},
                "asterinas_build": {"flake_lock_sha256": unchanged, "nixpkgs_sha256": unchanged,
                                    "rust_toolchain_sha256": unchanged},
                "dev_container": {"digest": "pinned"},
            }
            (repo / LOCK_PATH).write_text(json.dumps(lock))
            self.assertFalse(_probe_rebuild_required(repo, binary, "pinned"))
            for name in ("lifecycle.c", "lifecycle.h"):
                with self.subTest(name=name):
                    path = probe / name
                    path.write_text("changed")
                    self.assertTrue(_probe_rebuild_required(repo, binary, "pinned"))
                    path.write_text("original")
