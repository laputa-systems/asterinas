# SPDX-License-Identifier: MPL-2.0

import hashlib
import lzma
import json
import os
from pathlib import Path
import tempfile

from fixtures import xfs
from qualcore.persistence import parse_records, reconstruct_after_flush

HERE = Path(__file__).resolve().parent / "xfs-dirty"
LOG_SHA256 = "af1bf1e47f674222a78bf447135bd6f01a1c5608d47904d86bb53585294288d9"
IMAGE_SHA256 = "10e39098670b763084fb578236321fe9acdf844df8bd51c2ebbce500e146001e"
UNLINKED_LOG_SHA256 = "28f5f473e79e4b1795ad64a4cfe6229d73aa71a0a92dec38f6629f709e604f80"
UNLINKED_IMAGE_SHA256 = "2887ffc8e967dce7ee616410a02832bfea428c87a992486d76a48735cd8630c0"


def validate_clean(clean: Path) -> None:
    manifest = json.loads((HERE.parents[3] / xfs.MANIFEST_PATH).read_text())
    expected = next(entry["sha256"] for entry in manifest["fixtures"] if entry["name"] == "clean")
    if clean.stat().st_size != xfs.SIZE or xfs.sha256(clean) != expected:
        raise ValueError("clean XFS fixture does not match the pinned manifest")


def _materialize(clean: Path, output: Path, name: str, log_sha256: str, image_sha256: str, expected: list[tuple[int, int, int]]) -> None:
    validate_clean(clean)
    log = lzma.decompress((HERE / name).read_bytes())
    if hashlib.sha256(log).hexdigest() != log_sha256:
        raise ValueError("Linux write log hash mismatch")
    with tempfile.TemporaryDirectory(prefix=".xfs-cut-", dir=output.parent) as temporary:
        directory = Path(temporary)
        log_path, image = directory / "writes.log", directory / "image.xfs"
        log_path.write_bytes(log)
        records = parse_records(log_path)
        if [(r.sector, r.nr_sectors, r.flags) for r in records] != expected:
            raise ValueError("unexpected Linux write stream")
        if reconstruct_after_flush(clean, log_path, image) != len(expected) or xfs.sha256(image) != image_sha256:
            raise ValueError("Linux flush-prefix image hash mismatch")
        with image.open("rb") as recovered:
            os.fsync(recovered.fileno())
        os.link(image, output)


def materialize(clean: Path, output: Path) -> None:
    """Reconstruct the pinned Linux flush-prefix image without overwriting output."""
    _materialize(clean, output, "linux-crash-writes.log.xz", LOG_SHA256, IMAGE_SHA256, [
        (327738, 4096, 0), (192, 8, 0), (0, 0, 1), (327738, 6, 0), (0, 0, 1),
    ])


def materialize_unlinked(clean: Path, output: Path) -> None:
    """Reconstruct the Linux flush-prefix with an open unlinked inode."""
    _materialize(clean, output, "linux-unlinked-writes.log.xz", UNLINKED_LOG_SHA256, UNLINKED_IMAGE_SHA256, [
        (327738, 4096, 0), (192, 8, 0), (0, 0, 1), (327738, 6, 0), (0, 0, 1),
        (327744, 3, 0), (0, 0, 1),
    ])


def ensure(clean: Path, output: Path) -> None:
    """Create the cached image if missing, and reject a modified cache entry."""
    if not output.exists():
        materialize(clean, output)
    if xfs.sha256(output) != IMAGE_SHA256:
        raise ValueError("cached XFS flush-prefix image hash mismatch")


def ensure_unlinked(clean: Path, output: Path) -> None:
    """Create the cached open-unlinked image, rejecting a modified entry."""
    if not output.exists():
        materialize_unlinked(clean, output)
    if xfs.sha256(output) != UNLINKED_IMAGE_SHA256:
        raise ValueError("cached XFS open-unlinked image hash mismatch")
