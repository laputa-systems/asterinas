#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

import hashlib
import lzma
import os
from pathlib import Path
import struct
import subprocess
import tempfile

SIZE = 335544320
DIRTY_SHA256 = "aecb7ad452e531ef8f1d6f4b3c1c9472c759dd9f24839bd0a717302030b21cce"
HERE = Path(__file__).resolve().parent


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
    if len(payload) < 12 or payload[:8] != b"XFDELTA1":
        raise ValueError("invalid XFS dirty delta header")
    count = struct.unpack_from(">I", payload, 8)[0]
    if count > SIZE // 512 or len(payload) != 12 + count * 516:
        raise ValueError("invalid XFS dirty delta length")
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
            previous = -1
            for index in range(count):
                offset = 12 + index * 516
                sector = struct.unpack_from(">I", payload, offset)[0]
                if sector <= previous or sector >= SIZE // 512:
                    raise ValueError("invalid XFS dirty delta sector")
                destination.seek(sector * 512)
                destination.write(payload[offset + 4:offset + 516])
                previous = sector
            destination.flush()
            os.fsync(destination.fileno())
        if digest(temporary) != DIRTY_SHA256:
            raise ValueError("reconstructed XFS dirty fixture hash mismatch")
        os.link(temporary, output)
    finally:
        temporary.unlink(missing_ok=True)

