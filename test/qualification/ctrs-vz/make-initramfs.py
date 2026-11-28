# SPDX-License-Identifier: MPL-2.0

import hashlib
import sys
from pathlib import Path

if len(sys.argv) != 3:
    raise SystemExit("usage: make-initramfs.py INIT OUTPUT")

init = Path(sys.argv[1]).read_bytes()
if hashlib.sha256(init).hexdigest() != "f285a933855b9a54adaf66fb1d61d4534f266f4ff9eb967464bdc7ee838abace":
    raise SystemExit("unexpected init executable")

archive = bytearray()
entries = (
    ("dev", 0xA3DBC3, 0o40755, 0x6B0B3876, 0x24, b""),
    ("proc", 0xA3DBC1, 0o40755, 0x6B0B3876, 0x24, b""),
    ("sys", 0xA3DBC5, 0o40755, 0x6B0B3876, 0x24, b""),
    ("init", 0xA3DBC6, 0o100755, 0x6B0B3876, 0x24, init),
    ("TRAILER!!!", 0, 0, 0, 0, b""),
)
for name, inode, mode, mtime, device, data in entries:
    encoded_name = name.encode() + b"\0"
    fields = (inode, mode, 0, 0, 1, mtime, len(data), 0, device, 0, 0, len(encoded_name), 0)
    archive.extend(b"070701" + "".join(f"{field:08X}" for field in fields).encode())
    archive.extend(encoded_name)
    archive.extend(b"\0" * (-len(archive) % 4))
    archive.extend(data)
    archive.extend(b"\0" * (-len(archive) % 4))
archive.extend(b"\0" * (-len(archive) % 512))
if hashlib.sha256(archive).hexdigest() != "050890cd0ed69301b689f4c0806bb84794772502efeb75a597656d6202767681":
    raise SystemExit("unexpected initramfs archive")
Path(sys.argv[2]).write_bytes(archive)
