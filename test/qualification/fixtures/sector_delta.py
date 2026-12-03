# SPDX-License-Identifier: MPL-2.0

import struct


SECTOR_SIZE = 512


def parse_xfdelta(payload: bytes, image_size_bytes: int) -> list[tuple[int, bytes]]:
    """Decode the bounded XFDELTA1 list of whole-sector replacements."""
    if image_size_bytes <= 0 or image_size_bytes % SECTOR_SIZE:
        raise ValueError("invalid XFDELTA1 image size")
    if len(payload) < 12 or payload[:8] != b"XFDELTA1":
        raise ValueError("invalid XFDELTA1 header")
    count = struct.unpack_from(">I", payload, 8)[0]
    if count > image_size_bytes // SECTOR_SIZE or len(payload) != 12 + count * (4 + SECTOR_SIZE):
        raise ValueError("invalid XFDELTA1 length")

    records = []
    previous = -1
    for index in range(count):
        offset = 12 + index * (4 + SECTOR_SIZE)
        sector = struct.unpack_from(">I", payload, offset)[0]
        if sector <= previous or sector >= image_size_bytes // SECTOR_SIZE:
            raise ValueError("invalid XFDELTA1 sector ordering")
        records.append((sector, payload[offset + 4:offset + 4 + SECTOR_SIZE]))
        previous = sector
    return records
