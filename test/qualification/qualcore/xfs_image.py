# SPDX-License-Identifier: MPL-2.0

import io
import json
from pathlib import Path

from .evidence import EvidenceBundle
from .filecopy import copy_file
from .inspection_container import InspectionContainer
from .lock import DEV_IMAGE
from .persistence import LogRecord, crash_cuts, durable_writes, parse_records


def reconstruct_torn_first_record(seed: Path, log: Path, output: Path, retained: str) -> LogRecord:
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
        records = {"header": header, "data": data}
        if retained not in records:
            raise ValueError(f"unknown XFS log sector {retained!r}")
        record = records[retained]
        stream.seek(record.payload_offset)
        sector = stream.read(512)
        if len(sector) != 512 or sector == bytes(512):
            raise ValueError(f"missing XFS log {retained} bytes")
    with seed.open("rb") as stream:
        stream.seek(header.sector * 512)
        if stream.read(1024) != bytes(1024):
            raise ValueError("this fixture requires two unused sectors after the mkfs log record")
    copy_file(seed, output)
    with output.open("r+b") as stream:
        stream.seek(record.sector * 512)
        stream.write(sector)
    return record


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
