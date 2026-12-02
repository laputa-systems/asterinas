import os
import stat
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path

from .initramfs import CpioEntry, newc_archive, probe_entries
from .util import atomic_write_bytes


def tree_entries(source: Path, name: Path) -> Iterator[CpioEntry]:
    mode = source.lstat().st_mode
    if stat.S_ISDIR(mode):
        if name.parts:
            yield CpioEntry(name.as_posix(), mode)
        for child in sorted(source.iterdir()):
            yield from tree_entries(child, name / child.name)
    elif stat.S_ISREG(mode):
        yield CpioEntry(name.as_posix(), mode, source.read_bytes())
    elif stat.S_ISLNK(mode):
        yield CpioEntry(name.as_posix(), mode, os.fsencode(os.readlink(source)))
    else:
        raise ValueError(f"unsupported guest image file: {source}")


def build_apps_image(layout: Path, probe: Path, payload: Path, destination: Path) -> None:
    entries = {entry.name: entry for entry in probe_entries(probe.read_bytes(), payload.read_bytes())}
    for entry in tree_entries(layout, Path()):
        previous = entries.get(entry.name)
        if previous is not None:
            if stat.S_ISDIR(entry.mode) and stat.S_ISDIR(previous.mode):
                continue
            raise ValueError(f"guest layout overrides probe entry: {entry.name}")
        entries[entry.name] = entry
    closure = subprocess.check_output(["nix-store", "--query", "--requisites", str(layout)], text=True)
    store_entries = [CpioEntry(directory, stat.S_IFDIR | 0o755) for directory in ("nix", "nix/store")]
    for output in sorted(map(Path, closure.splitlines())):
        if output.parent != Path("/nix/store"):
            raise ValueError(f"invalid store path in guest closure: {output}")
        if output != layout:
            store_entries.extend(tree_entries(output, output.relative_to("/")))
    atomic_write_bytes(destination, newc_archive([*entries.values(), *store_entries]))


if __name__ == "__main__":
    build_apps_image(*map(Path, sys.argv[1:]))
