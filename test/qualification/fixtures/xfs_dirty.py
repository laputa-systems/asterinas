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


def validate_clean(clean: Path) -> None:
    manifest = json.loads((HERE.parents[3] / xfs.MANIFEST_PATH).read_text())
    expected = next(entry["sha256"] for entry in manifest["fixtures"] if entry["name"] == "clean")
    if clean.stat().st_size != xfs.SIZE or xfs.sha256(clean) != expected:
        raise ValueError("clean XFS fixture does not match the pinned manifest")


def materialize(clean: Path, output: Path) -> None:
    """Reconstruct the pinned Linux flush-prefix image without overwriting output."""
    validate_clean(clean)
    log = lzma.decompress((HERE / "linux-crash-writes.log.xz").read_bytes())
    if hashlib.sha256(log).hexdigest() != LOG_SHA256:
        raise ValueError("Linux write log hash mismatch")
    with tempfile.TemporaryDirectory(prefix=".xfs-cut-", dir=output.parent) as temporary:
        directory = Path(temporary)
        log_path, image = directory / "writes.log", directory / "image.xfs"
        log_path.write_bytes(log)
        records = parse_records(log_path)
        if [(r.sector, r.nr_sectors, r.flags) for r in records] != [
            (327738, 4096, 0), (192, 8, 0), (0, 0, 1),
            (327738, 6, 0), (0, 0, 1),
        ]:
            raise ValueError("unexpected Linux write stream")
        if reconstruct_after_flush(clean, log_path, image) != 5 or xfs.sha256(image) != IMAGE_SHA256:
            raise ValueError("Linux flush-prefix image hash mismatch")
        with image.open("rb") as recovered:
            os.fsync(recovered.fileno())
        os.link(image, output)


def ensure(clean: Path, output: Path) -> None:
    """Create the cached image if missing, and reject a modified cache entry."""
    if not output.exists():
        materialize(clean, output)
    if xfs.sha256(output) != IMAGE_SHA256:
        raise ValueError("cached XFS flush-prefix image hash mismatch")
