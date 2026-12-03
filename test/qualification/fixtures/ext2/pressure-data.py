# SPDX-License-Identifier: MPL-2.0

import sys
from pathlib import Path

BLOCK_BYTES = 4096
WRITEBACK_BLOCKS = 128


def seed(staging: Path) -> None:
    megabyte = b"P" * 1024 * 1024
    with (staging / "pressure.bin").open("wb") as pressure:
        for _ in range(32):
            pressure.write(megabyte)
    with (staging / "victim.bin").open("wb") as victim:
        for page in range(1024):
            victim.write(page.to_bytes(8, "little") + bytes([page % 251]) * (BLOCK_BYTES - 8))
    with (staging / "writeback.bin").open("wb") as victim:
        for page in range(WRITEBACK_BLOCKS):
            victim.write(page.to_bytes(8, "little") + bytes([page % 251 + 1]) * (BLOCK_BYTES - 8))
    (staging / "writeback-bmap.commands").write_text(
        "".join(f"bmap /writeback.bin {page}\n" for page in range(WRITEBACK_BLOCKS)),
        encoding="ascii",
    )


def validate_writeback_map(staging: Path) -> None:
    image = staging / "image"
    reference = (staging / "writeback.bin").read_bytes()
    device_blocks = image.stat().st_size // BLOCK_BYTES
    bmap = [
        int(line)
        for line in (staging / "writeback-bmap").read_text(encoding="ascii").splitlines()
        if line.isdecimal()
    ]
    if (len(reference) != WRITEBACK_BLOCKS * BLOCK_BYTES or len(bmap) != WRITEBACK_BLOCKS
            or len(set(bmap)) != len(bmap) or any(not 0 < block < device_blocks for block in bmap)):
        raise SystemExit("invalid physical block map for the writeback fixture")

    with image.open("rb") as disk:
        for logical, physical in enumerate(bmap):
            disk.seek(physical * BLOCK_BYTES)
            offset = logical * BLOCK_BYTES
            if disk.read(BLOCK_BYTES) != reference[offset:offset + BLOCK_BYTES]:
                raise SystemExit(f"writeback fixture raw bytes differ at logical block {logical}")

    (staging / "writeback-blocks.txt").write_text(
        "".join(f"{physical}\n" for physical in bmap), encoding="ascii",
    )


def main() -> None:
    operation, directory = sys.argv[1:]
    staging = Path(directory)
    if operation == "seed":
        seed(staging)
    elif operation == "writeback-map":
        validate_writeback_map(staging)
    else:
        raise SystemExit(f"unknown pressure fixture operation: {operation}")


if __name__ == "__main__":
    main()
