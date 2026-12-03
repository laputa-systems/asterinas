#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

import hashlib
import lzma
import os
from pathlib import Path
import subprocess
import sys
import tempfile

SIZE = 335544320
DIRTY_SHA256 = "aecb7ad452e531ef8f1d6f4b3c1c9472c759dd9f24839bd0a717302030b21cce"
HERE = Path(__file__).resolve().parent


def parse_delta(payload: bytes) -> list[tuple[int, bytes]]:
    qualification = str(HERE.parents[1])
    if qualification not in sys.path:
        sys.path.insert(0, qualification)
    from fixtures.sector_delta import parse_xfdelta

    return parse_xfdelta(payload, SIZE)


def digest(path: Path) -> str:
    """Return the SHA-256 of a file, following input symlinks."""
    value = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            value.update(chunk)
    return value.hexdigest()


def validate_clean(clean: Path) -> None:
    """Check the clean image against the current XFS fixture manifest."""
    manifest = HERE.parent / "xfs" / "manifest.json"
    expected = subprocess.run(
        ["jaq", "-er", '.fixtures[] | select(.name == "clean") | .sha256', str(manifest)],
        check=True, capture_output=True, text=True, timeout=30,
    ).stdout.strip()
    if clean.stat().st_size != SIZE or digest(clean) != expected:
        raise ValueError("clean XFS fixture does not match the pinned manifest")


def materialize(clean: Path, output: Path) -> None:
    """Atomically create the pinned dirty image, refusing an existing output."""
    validate_clean(clean)
    payload = lzma.decompress((HERE / "linux.delta.xz").read_bytes())
    records = parse_delta(payload)
    descriptor, name = tempfile.mkstemp(prefix=".xfs-dirty-", dir=output.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "w+b") as destination:
            with clean.open("rb") as source:
                while chunk := source.read(1024 * 1024):
                    if any(chunk):
                        destination.write(chunk)
                    else:
                        destination.seek(len(chunk), 1)
            destination.truncate(SIZE)
            for sector, data in records:
                destination.seek(sector * 512)
                destination.write(data)
            destination.flush()
            os.fsync(destination.fileno())
        if digest(temporary) != DIRTY_SHA256:
            raise ValueError("reconstructed XFS dirty fixture hash mismatch")
        os.link(temporary, output)
    finally:
        temporary.unlink(missing_ok=True)

