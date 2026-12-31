# SPDX-License-Identifier: MPL-2.0
"""Crash-cut persistence model over bounded ``blklogwrites`` logs.

A write becomes durable only when a flush record follows it. Every flush
record therefore defines an admissible crash cut: a prefix of the log in
which all preceding data writes are durable and later writes are volatile.
Between two flushes a crash may keep any subset of the written sectors.
A single sector keeps its old or its new contents.
The model is deliberately independent of any particular filesystem so that
the same cut enumeration can validate both kernels and the omitted-sync
control.
"""

import struct
from dataclasses import dataclass
from pathlib import Path

from .adapter import (
    LOG_DISCARD_FLAG,
    LOG_FLAG_MASK,
    LOG_FLUSH_FLAG,
    LOG_FUA_FLAG,
    LOG_MARK_FLAG,
    MAX_LOG_BYTES,
    MAX_RECORD_SECTORS,
    MAX_SECTOR_INDEX,
    MAX_SECTOR_SIZE,
    WRITE_LOG_ENTRY_SIZE,
    WRITE_LOG_MAGIC,
    WRITE_LOG_SUPER_SIZE,
    WRITE_LOG_VERSION,
    validate_blklogwrites,
)
from .filecopy import copy_sparse


@dataclass(frozen=True)
class LogRecord:
    index: int
    sector: int
    nr_sectors: int
    flags: int
    sector_size: int
    payload_offset: int


def parse_records(path: Path) -> list[LogRecord]:
    """Parses a validated log into bounded records."""
    failures = validate_blklogwrites(path, expect_writes=None)
    if failures:
        raise ValueError("; ".join(failures))
    size = path.stat().st_size
    with path.open("rb") as log:
        magic, version, entries, sector_size = struct.unpack(
            "<QQQI", log.read(WRITE_LOG_SUPER_SIZE)
        )
        if (
            magic != WRITE_LOG_MAGIC
            or version != WRITE_LOG_VERSION
            or sector_size < 512
            or sector_size > MAX_SECTOR_SIZE
            or sector_size & (sector_size - 1)
            or size > MAX_LOG_BYTES
        ):
            raise ValueError("invalid blklogwrites superblock")
        offset = sector_size
        records: list[LogRecord] = []
        for index in range(entries):
            if offset + WRITE_LOG_ENTRY_SIZE > size:
                raise ValueError("truncated blklogwrites record")
            log.seek(offset)
            sector, nr_sectors, flags, data_len = struct.unpack(
                "<QQQQ", log.read(WRITE_LOG_ENTRY_SIZE)
            )
            if flags & ~LOG_FLAG_MASK or data_len != 0:
                raise ValueError("unsupported blklogwrites record")
            if sector > MAX_SECTOR_INDEX or nr_sectors > MAX_RECORD_SECTORS:
                raise ValueError("impossible blklogwrites geometry")
            records.append(LogRecord(index, sector, nr_sectors, flags, sector_size, offset + sector_size))
            if flags & LOG_DISCARD_FLAG or (
                flags & (LOG_FLUSH_FLAG | LOG_MARK_FLAG) and nr_sectors == 0
            ):
                offset += sector_size
            else:
                if nr_sectors == 0:
                    raise ValueError("data write with zero sectors")
                offset += sector_size + nr_sectors * sector_size
        return records


def is_flush(record: LogRecord) -> bool:
    return (
        bool(record.flags & LOG_FLUSH_FLAG)
        and not record.flags & LOG_MARK_FLAG
        and record.nr_sectors == 0
    )


def is_data_write(record: LogRecord) -> bool:
    return (
        not record.flags & LOG_DISCARD_FLAG
        and not is_flush(record)
        and record.nr_sectors > 0
    )


def enumerate_crash_cuts(records: list[LogRecord]) -> list[int]:
    """Returns admissible cut points: before any write and after each flush."""
    cuts = [0]
    for record in records:
        if is_flush(record):
            cuts.append(record.index + 1)
    return cuts


def durable_writes(records: list[LogRecord], cut: int) -> list[LogRecord]:
    """Returns the data writes that survived a crash at `cut`."""
    return [record for record in records[:cut] if is_data_write(record)]


def omitted_sync_detected(records: list[LogRecord]) -> bool:
    """True when a data write has no later flush and is volatile at every cut."""
    last_flush = max(
        (record.index for record in records if is_flush(record)), default=-1
    )
    return any(
        is_data_write(record) and record.index > last_flush for record in records
    )


def crash_cuts(path: Path) -> list[int]:
    """Returns the admissible cuts of a log that contains only writes and flushes."""
    records = parse_records(path)
    if any(record.flags & (LOG_FUA_FLAG | LOG_DISCARD_FLAG | LOG_MARK_FLAG) for record in records):
        raise ValueError("crash model admits writes and flushes only")
    return enumerate_crash_cuts(records)


def unflushed_sectors(records: list[LogRecord], cut: int) -> list[LogRecord]:
    """Splits the data writes between `cut` and the next flush into sectors."""
    sectors = []
    for record in records[cut:]:
        if is_flush(record):
            break
        if is_data_write(record):
            sectors.extend(
                LogRecord(record.index, record.sector + index, 1, record.flags, record.sector_size,
                          record.payload_offset + index * record.sector_size)
                for index in range(record.nr_sectors)
            )
    return sectors


def torn_cuts(path: Path, cut: int) -> list[tuple[int, ...]]:
    """Selects sectors written after `cut` that may survive a crash before the next flush.

    Each result indexes those sectors in write order. Up to four sectors give
    every proper subset. More sectors give each sector alone at both ends, all
    but one at both ends, both halves and both alternations. Keeping no sector
    is `cut`, and keeping all of them is the next cut.
    """
    count = len(unflushed_sectors(parse_records(path), cut))
    everything = range(count)
    if count <= 4:
        return [tuple(index for index in everything if mask >> index & 1) for mask in range(1, (1 << count) - 1)]
    half = count // 2
    parts = (
        slice(1), slice(count - 1, None), slice(count - 1), slice(1, None),
        slice(half), slice(half, None), slice(None, None, 2), slice(1, None, 2),
    )
    return [tuple(everything[part]) for part in parts]


def reconstruct_cut(seed: Path, path: Path, output: Path, cut: int, torn: tuple[int, ...] = ()) -> None:
    """Builds the image at an admissible crash cut, plus the `torn` sectors written after it."""
    if cut not in crash_cuts(path):
        raise ValueError(f"{cut} is not a flush-delimited crash cut")
    records = parse_records(path)
    unflushed = unflushed_sectors(records, cut)
    writes = durable_writes(records, cut) + [unflushed[index] for index in torn]
    limit = seed.stat().st_size
    for record in writes:
        if (record.sector + record.nr_sectors) * record.sector_size > limit:
            raise ValueError(f"write-log record {record.index} exceeds the seed image")
    with seed.open("rb") as source, path.open("rb") as log, output.open("xb") as recovered:
        copy_sparse(source, recovered)
        for record in writes:
            log.seek(record.payload_offset)
            recovered.seek(record.sector * record.sector_size)
            remaining = record.nr_sectors * record.sector_size
            while remaining:
                data = log.read(min(remaining, 1 << 20))
                if not data:
                    raise ValueError(f"write-log record {record.index} changed during replay")
                recovered.write(data)
                remaining -= len(data)


def reconstruct_after_flush(seed: Path, path: Path, output: Path) -> int:
    """Builds the minimum persisted image at the final completed flush."""
    cut = crash_cuts(path)[-1]
    reconstruct_cut(seed, path, output, cut)
    return cut
