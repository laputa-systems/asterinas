# SPDX-License-Identifier: MPL-2.0

import hashlib
import lzma
import json
import os
from pathlib import Path
import tempfile
from typing import NamedTuple

from fixtures import xfs
from fixtures.sector_delta import parse_xfdelta
from qualcore.persistence import parse_records, reconstruct_after_flush

HERE = Path(__file__).resolve().parent / "xfs-dirty"
LOG_SHA256 = "af1bf1e47f674222a78bf447135bd6f01a1c5608d47904d86bb53585294288d9"
IMAGE_SHA256 = "10e39098670b763084fb578236321fe9acdf844df8bd51c2ebbce500e146001e"
UNLINKED_LOG_SHA256 = "28f5f473e79e4b1795ad64a4cfe6229d73aa71a0a92dec38f6629f709e604f80"
UNLINKED_IMAGE_SHA256 = "2887ffc8e967dce7ee616410a02832bfea428c87a992486d76a48735cd8630c0"
ATTR_LOG_SHA256 = "e9f8f299ec8b0d0307d2a46d8d15f4829da0c54e78f34aa5ecb8ccb480c54a6f"
ATTR_IMAGE_SHA256 = "ae5724e4aa4661eb077dbb916e7e6926e9266f597bd8023ac2d15d8781337fd5"
EFI_LOG_SHA256 = "0559b623007f4773f325ff17e6f048bc3254a2332b84124a33ec138ecd302953"
EFI_IMAGE_SHA256 = "0d339c928dadee6c40faa7033f499e1e040d88223224a9821f1c013b304a75c7"
RUI_HOME_CUT_DELTA_SHA256 = "f3a4059292daeb034472af186652918363de1a80997f3fb3776ca6fc17d2aadc"
RUI_HOME_CUT_IMAGE_SHA256 = "64efd0dce5f104e418ff6c91072044a6b1087dfbe075f40c2ac26de09cedea2c"
FRAGMENTED_LOG_SHA256 = "f1be59051a48afc4b553c1a9bd39bfc761024a0bb3ad6c628fd1e371de041f0c"
FRAGMENTED_IMAGE_SHA256 = "278d931bef08da6f31c46a4949c3bac041c3b054e2966fc3c2bc8c21caeb0f83"
SHARED_LOG_SHA256 = "933364ac143479dbe9da265ee89e9abe0df57a489262e63056324f94444a3fcf"
SHARED_IMAGE_SHA256 = "fce09cdf96f38f9618b1b171db1f91f62f2736fdc89efa36e39460fc2b0c0a99"


class Recording(NamedTuple):
    """What Linux wrote to `clean.xfs` before it stopped, in `linux-NAME-writes.log.xz`, and the image that this left."""
    log_sha256: str
    image_sha256: str
    records: int


RECORDINGS = {
    "staging": Recording("c4d8782f768f79695532f18040e54a67b68065ba8278a172ac966f3f3e130463",
                         "3c0bca1009bdbe2b88bf7c80f3c7ff47e3494adb5e92013195b80acdbaea3d2c", 19),
    "workload": Recording("67acfe0f2118611c48d86424f1e117d171781c877e5b16e6991286fa90ff62c6",
                          "852919a275f07b76efd079cc3507c5a58a9f9754859e1afbc34912eb26e0d35d", 353),
}


def validate_clean(clean: Path) -> None:
    manifest = json.loads((HERE.parents[3] / xfs.MANIFEST_PATH).read_text())
    expected = next(entry["sha256"] for entry in manifest["fixtures"] if entry["name"] == "clean")
    if clean.stat().st_size != xfs.SIZE or xfs.sha256(clean) != expected:
        raise ValueError("clean XFS fixture does not match the pinned manifest")


def _materialize(clean: Path, output: Path, name: str, log_sha256: str, image_sha256: str, expected: list[tuple[int, int, int]] | None, cut: int) -> None:
    validate_clean(clean)
    log = lzma.decompress((HERE / name).read_bytes())
    if hashlib.sha256(log).hexdigest() != log_sha256:
        raise ValueError("Linux write log hash mismatch")
    with tempfile.TemporaryDirectory(prefix=".xfs-cut-", dir=output.parent) as temporary:
        directory = Path(temporary)
        log_path, image = directory / "writes.log", directory / "image.xfs"
        log_path.write_bytes(log)
        records = parse_records(log_path)
        if expected is not None and [(r.sector, r.nr_sectors, r.flags) for r in records] != expected:
            raise ValueError("unexpected Linux write stream")
        if reconstruct_after_flush(clean, log_path, image) != cut or xfs.sha256(image) != image_sha256:
            raise ValueError("Linux flush-prefix image hash mismatch")
        with image.open("rb") as recovered:
            os.fsync(recovered.fileno())
        os.link(image, output)


def materialize(clean: Path, output: Path) -> None:
    """Reconstruct the pinned Linux flush-prefix image without overwriting output."""
    _materialize(clean, output, "linux-crash-writes.log.xz", LOG_SHA256, IMAGE_SHA256, [
        (327738, 4096, 0), (192, 8, 0), (0, 0, 1), (327738, 6, 0), (0, 0, 1),
    ], 5)


def materialize_unlinked(clean: Path, output: Path) -> None:
    """Reconstruct the Linux flush-prefix with an open unlinked inode."""
    _materialize(clean, output, "linux-unlinked-writes.log.xz", UNLINKED_LOG_SHA256, UNLINKED_IMAGE_SHA256, [
        (327738, 4096, 0), (192, 8, 0), (0, 0, 1), (327738, 6, 0), (0, 0, 1),
        (327744, 3, 0), (0, 0, 1),
    ], 7)


def materialize_attr(clean: Path, output: Path) -> None:
    """Reconstruct the Linux attribute-leaf split flush-prefix image."""
    _materialize(clean, output, "linux-attr-writes.log.xz", ATTR_LOG_SHA256, ATTR_IMAGE_SHA256, [
        (327738, 4096, 0), (0, 0, 1), (327738, 54, 0), (0, 0, 1),
    ], 4)


def materialize_efi(clean: Path, output: Path) -> None:
    """Reconstruct the Linux flush-prefix with completed reverse-map unmaps."""
    _materialize(clean, output, "linux-efi-writes.log.xz", EFI_LOG_SHA256, EFI_IMAGE_SHA256, None, 1043)


def materialize_fragmented(clean: Path, output: Path) -> None:
    """Reconstruct the Linux flush-prefix containing logged B-tree roots."""
    _materialize(clean, output, "linux-fragmented-writes.log.xz", FRAGMENTED_LOG_SHA256,
                 FRAGMENTED_IMAGE_SHA256, None, 131)


def materialize_shared(clean: Path, output: Path) -> None:
    """Reconstruct the volume on which Linux made files that share blocks and unmounted."""
    _materialize(clean, output, "linux-shared-writes.log.xz", SHARED_LOG_SHA256, SHARED_IMAGE_SHA256, None, 64)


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


def ensure_shared(clean: Path, output: Path) -> None:
    """Create the cached image with shared blocks, rejecting a modified entry."""
    if not output.exists():
        materialize_shared(clean, output)
    if xfs.sha256(output) != SHARED_IMAGE_SHA256:
        raise ValueError("cached XFS shared-extent image hash mismatch")


def ensure_attr(clean: Path, output: Path) -> None:
    """Create the cached attribute split image, rejecting a modified entry."""
    if not output.exists():
        materialize_attr(clean, output)
    if xfs.sha256(output) != ATTR_IMAGE_SHA256:
        raise ValueError("cached XFS attribute split image hash mismatch")


def ensure_efi(clean: Path, output: Path) -> None:
    """Create the cached RUI image, rejecting a modified entry."""
    if not output.exists():
        materialize_efi(clean, output)
    if xfs.sha256(output) != EFI_IMAGE_SHA256:
        raise ValueError("cached XFS extent-free image hash mismatch")


def ensure_recording(name: str, clean: Path, output: Path) -> None:
    """Create the cached image of a recording, rejecting a modified entry."""
    recording = RECORDINGS[name]
    if not output.exists():
        _materialize(clean, output, f"linux-{name}-writes.log.xz", recording.log_sha256, recording.image_sha256, None, recording.records)
    if xfs.sha256(output) != recording.image_sha256:
        raise ValueError(f"cached XFS {name} image hash mismatch")


def materialize_rui_home_cut(efi: Path, output: Path) -> None:
    """Apply the pinned RUI home-sector persistence delta to the Linux EFI image."""
    if efi.stat().st_size != xfs.SIZE or xfs.sha256(efi) != EFI_IMAGE_SHA256:
        raise ValueError("XFS RUI home-cut source does not match the pinned EFI image")
    delta = lzma.decompress((HERE / "rui-home-cut.delta.xz").read_bytes())
    if hashlib.sha256(delta).hexdigest() != RUI_HOME_CUT_DELTA_SHA256:
        raise ValueError("XFS RUI home-cut delta hash mismatch")
    records = parse_xfdelta(delta, xfs.SIZE)
    sectors = [sector for sector, _ in records]
    if sectors != [41, *range(329287, 329297)]:
        raise ValueError("unexpected XFS RUI home-cut sector set")

    descriptor, name = tempfile.mkstemp(prefix=".xfs-rui-cut-", dir=output.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "w+b") as destination, efi.open("rb") as source:
            while chunk := source.read(1024 * 1024):
                destination.write(chunk)
            for sector, data in records:
                destination.seek(sector * 512)
                destination.write(data)
            destination.flush()
            os.fchmod(destination.fileno(), 0o644)
            os.fsync(destination.fileno())
        if xfs.sha256(temporary) != RUI_HOME_CUT_IMAGE_SHA256:
            raise ValueError("reconstructed XFS RUI home-cut image hash mismatch")
        try:
            os.link(temporary, output)
        except FileExistsError:
            if xfs.sha256(output) != RUI_HOME_CUT_IMAGE_SHA256:
                raise ValueError("concurrently published XFS RUI home-cut image hash mismatch")
    finally:
        temporary.unlink(missing_ok=True)


def ensure_rui_home_cut(efi: Path, output: Path) -> None:
    """Create the old-header RUI home cut, rejecting a modified cache entry."""
    if not output.exists():
        materialize_rui_home_cut(efi, output)
    if xfs.sha256(output) != RUI_HOME_CUT_IMAGE_SHA256:
        raise ValueError("cached XFS RUI home-cut image hash mismatch")


def ensure_all(directory: Path) -> None:
    """Create every image derived from `clean.xfs` in the fixture directory."""
    clean = directory / "clean.xfs"
    ensure(clean, directory / "dirty-cut.xfs")
    ensure_unlinked(clean, directory / "unlinked.xfs")
    ensure_shared(clean, directory / "shared.xfs")
    ensure_attr(clean, directory / "attr-cut.xfs")
    ensure_efi(clean, directory / "efi-cut.xfs")
    ensure_rui_home_cut(directory / "efi-cut.xfs", directory / "rui-home-cut.xfs")
    for name in RECORDINGS:
        ensure_recording(name, clean, directory / f"{name}.xfs")
