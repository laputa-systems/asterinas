import struct
from pathlib import Path

from .adapter import (
    LOG_DISCARD_FLAG,
    LOG_FLUSH_FLAG,
    LOG_MARK_FLAG,
    WRITE_LOG_ENTRY_SIZE,
    WRITE_LOG_SUPER_SIZE,
    validate_blklogwrites,
)


def validate_storage_log(path: Path, *, expect_writes: bool) -> list[str]:
    failures = validate_blklogwrites(path)
    if expect_writes:
        return failures
    if failures not in ([], ["blklogwrites log records no writes"], ["blklogwrites log records no data writes"]):
        return failures
    with path.open("rb") as log:
        _, _, entries, sector_size = struct.unpack("<QQQI", log.read(WRITE_LOG_SUPER_SIZE))
        if path.stat().st_size < sector_size:
            return ["blklogwrites superblock sector is truncated"]
        if not failures:
            return ["blklogwrites log records unexpected data writes"]
        offset = sector_size
        for _ in range(entries):
            log.seek(offset)
            _, nr_sectors, flags, _ = struct.unpack("<QQQQ", log.read(WRITE_LOG_ENTRY_SIZE))
            if flags & LOG_DISCARD_FLAG:
                return ["blklogwrites log records unexpected discard"]
            control_only = bool(flags & (LOG_FLUSH_FLAG | LOG_MARK_FLAG)) and nr_sectors == 0
            offset += sector_size + (0 if control_only else nr_sectors * sector_size)
    return []
