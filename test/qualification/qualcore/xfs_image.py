# SPDX-License-Identifier: MPL-2.0

import io
import json
from pathlib import Path

from .evidence import EvidenceBundle
from .filecopy import copy_file
from .inspection_container import InspectionContainer
from .lock import DEV_IMAGE
from .persistence import LogRecord, crash_cuts, durable_writes, parse_records


def reconstruct_torn_first_record(seed: Path, log: Path, output: Path, retained: str) -> list[LogRecord]:
    """Copies the seed with part of its first transaction and returns the records of the sectors it added.

    `retained` names one sector, or is `checksum` for both of them with a byte of the data changed.
    """
    cuts = crash_cuts(log)
    if len(cuts) < 2:
        raise ValueError("XFS transaction has no completed flush")
    writes = durable_writes(parse_records(log), cuts[1])
    if (
        len(writes) != 2
        or any(record.sector_size != 512 or record.nr_sectors != 1 for record in writes)
        or writes[1].sector != writes[0].sector + 1
        or (writes[1].sector + 1) * 512 > seed.stat().st_size
    ):
        raise ValueError("first XFS transaction did not write two adjacent 512-byte sectors")

    header, data = writes
    with log.open("rb") as stream:
        stream.seek(header.payload_offset)
        if stream.read(4) != bytes.fromhex("feedbabe"):
            raise ValueError("first write does not start with an XFS log header")
        choices = {"header": [header], "data": [data], "checksum": [header, data]}
        if retained not in choices:
            raise ValueError(f"unknown part of an XFS log record {retained!r}")
        records = choices[retained]
        sectors = []
        for record in records:
            stream.seek(record.payload_offset)
            sector = bytearray(stream.read(512))
            if len(sector) != 512 or sector == bytes(512):
                raise ValueError(f"missing XFS log {retained} bytes")
            sectors.append(sector)
    if retained == "checksum":
        sectors[1][100] ^= 1
    with seed.open("rb") as stream:
        stream.seek(header.sector * 512)
        if stream.read(1024) != bytes(1024):
            raise ValueError("this fixture requires two unused sectors after the mkfs log record")
    copy_file(seed, output)
    with output.open("r+b") as stream:
        for record, sector in zip(records, sectors, strict=True):
            stream.seek(record.sector * 512)
            stream.write(sector)
    return records


def inspect_xfs_image(repo: Path, bundle: EvidenceBundle, label: str, image: Path) -> int:
    inspection = bundle.work_dir / label
    inspection.mkdir()
    image_hash = bundle.register_file(f"{label}/image.xfs", image)["sha256"]
    clone = inspection / "repair.xfs"
    copy_file(image, clone)
    container = InspectionContainer()
    command = [
        "docker", "run", "--rm", "--name", container.name, "-v", f"{repo}:/root/asterinas:ro",
        "-v", "asterinas-qualification-nix:/nix", "-w", "/root/asterinas", DEV_IMAGE,
        "sh", "-ceu",
        'result=$(nix-build --no-out-link test/qualification/adapter/xfsprogs.nix); '
        'printf "xfsprogs=%s\\n" "$result" >&2; exec "$result/bin/xfs_repair" -n "$1"',
        "inspection", str(clone.relative_to(repo)),
    ]
    result = container.run(command, timeout=180)
    with io.TextIOWrapper(io.BytesIO(result.stdout)) as stdout, io.TextIOWrapper(io.BytesIO(result.stderr)) as stderr:
        report = {"image_sha256": image_hash, "argv": command, "returncode": result.returncode,
                  "stdout": stdout.read(), "stderr": stderr.read()}
    bundle.register_artifact(f"{label}/inspection.json", (json.dumps(report, indent=2) + "\n").encode())
    return result.returncode
