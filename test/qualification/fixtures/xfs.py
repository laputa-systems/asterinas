# SPDX-License-Identifier: MPL-2.0
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
from pathlib import Path
from typing import Any

from qualcore.lock import DEV_IMAGE

FIXTURE_DIR = Path("target/qualification/inputs/xfs")
MANIFEST_PATH = Path("test/qualification/fixtures/xfs/manifest.json")
NAMES = ("clean", "multi-ag", "sparse", "fragmented", "dirs", "xattrs", "nearly-full")
CORRUPTIONS = ("bad-superblock-crc", "bad-agf-magic", "unknown-incompat")
SIZE = 320 * 1024 * 1024
EPOCH = 946684800
FEATURES = {
    "crc": "on: required for v5",
    "ftype": "on: required for v5",
    "finobt": "on: xfsprogs default supported by Linux 6.18",
    "sparse": "on: xfsprogs default supported by Linux 6.18",
    "rmapbt": "on: xfsprogs default supported by Linux 6.18",
    "reflink": "on: xfsprogs default supported by Linux 6.18",
    "inobtcount": "on: xfsprogs default supported by Linux 6.18",
    "bigtime": "on: xfsprogs default supported by Linux 6.18",
    "nrext64": "on: xfsprogs default supported by Linux 6.18",
    "exchange": "on: xfsprogs default supported by Linux 6.18",
    "parent": "on: xfsprogs default supported by Linux 6.18",
    "metadir": "off: Linux 6.18 marks it experimental",
    "realtime": "off: no realtime volume",
    "rtgroups": "off: no realtime volume; Linux 6.18 marks metadir experimental",
    "quota": "off: xfsprogs default",
    "external_log": "off: xfsprogs default is an internal log",
    "zoned": "off: no realtime volume",
    "ascii-ci": "off: xfsprogs default",
    "attr2": "on: xfsprogs default",
    "projid32bit": "on: xfsprogs default",
    "lazy-count": "on: xfsprogs default",
    "autofsck": "unset: xfsprogs default leaves the property absent",
    "max_atomic_write": "unset: xfsprogs default",
}


def command(args: list[str], env: dict[str, str] | None = None) -> str:
    result = subprocess.run(args, text=True, capture_output=True, env=env)
    if result.returncode:
        raise RuntimeError(f"{args!r} exited {result.returncode}: {result.stdout}\n{result.stderr}")
    return result.stdout


def create_source(root: Path, name: str) -> None:
    root.mkdir()
    (root / "marker").write_text(f"xfs-{name}\n")
    (root / "link-local").symlink_to("marker")
    (root / "link-remote").symlink_to("z" * 700)
    if name == "clean":
        (root / "nested").mkdir()
        (root / "nested" / "inner").write_text("nested content\n")
    if name == "multi-ag":
        with (root / "bulk").open("wb") as stream:
            for _ in range(160):
                stream.write(b"M" * (1024 * 1024))
    if name in ("sparse", "fragmented"):
        with (root / "extents").open("wb") as stream:
            count = 1200 if name == "fragmented" else 3
            for index in range(count):
                stream.seek(index * 8192 if name == "fragmented" else index * 32 * 1024 * 1024)
                stream.write(bytes([65 + index % 26]) * 4096)
    if name == "dirs":
        for directory, count, length in (("shortform", 2, 8), ("block", 40, 24), ("leaf", 250, 80), ("node", 1600, 180)):
            path = root / directory
            path.mkdir()
            for index in range(count):
                (path / (f"{index:05d}" + "a" * (length - 5))).touch()
    if name == "xattrs":
        os.mknod(root / "device", 0o20600, os.makedev(5, 1))
        for label in ("shortform", "leaf", "node", "remote", "acl"):
            (root / label).touch()
        os.setxattr(root / "shortform", "user.small", b"small")
        for index in range(30):
            os.setxattr(root / "leaf", f"user.entry{index:02d}", bytes([index]) * 80)
        for index in range(150):
            os.setxattr(root / "node", f"user.node{index:03d}", bytes([index]) * 80)
        os.setxattr(root / "remote", "user.large", b"R" * 16000)
        entries = ((1, 0xffffffff, 7), (2, 1234, 4), (4, 0xffffffff, 5), (16, 0xffffffff, 5), (32, 0xffffffff, 0))
        acl = struct.pack(">I", len(entries)) + b"".join(struct.pack(">IIHH", tag, ident, perm, 0) for tag, ident, perm in entries)
        os.setxattr(root / "acl", "trusted.SGI_ACL_FILE", acl)
        os.chmod(root / "acl", 0o750)
        (root / "acl-dir").mkdir()
        os.setxattr(root / "acl-dir", "trusted.SGI_ACL_DEFAULT", acl)
    if name == "nearly-full":
        with (root / "bulk").open("wb") as stream:
            for _ in range(245):
                stream.write(b"F" * (1024 * 1024))
    for path, directories, files in os.walk(root, topdown=False):
        for entry in directories + files:
            os.utime(Path(path) / entry, (EPOCH, EPOCH), follow_symlinks=False)
        os.utime(path, (EPOCH, EPOCH), follow_symlinks=False)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def build_container(repo: Path) -> None:
    tools = Path(command(["nix-build", "--no-out-link", "test/qualification/adapter/xfsprogs.nix"]).strip()) / "bin"
    output = repo / FIXTURE_DIR
    output.mkdir(parents=True, exist_ok=True)
    manifest = {"schema": 1, "revision": "xfs-v5-v1", "features": FEATURES, "fixtures": []}
    env = os.environ.copy()
    env["SOURCE_DATE_EPOCH"] = str(EPOCH)
    env["DETERMINISTIC_SEED"] = "1"
    staging = output / "staging"
    staging.mkdir(exist_ok=True)
    command(["mount", "-t", "tmpfs", "-o", "size=512m", "tmpfs", str(staging)])
    try:
        build_images(tools, output, staging, env, manifest)
    finally:
        failure = sys.exception()
        try:
            command(["umount", str(staging)])
            staging.rmdir()
        except Exception as cleanup_error:
            if failure is None:
                raise
            failure.add_note(f"staging cleanup failed: {cleanup_error}")
    print(json.dumps(manifest))


def build_images(tools: Path, output: Path, staging: Path, env: dict[str, str], manifest: dict[str, Any]) -> None:
    for name in NAMES:
        source = staging / f"{name}-source"
        if source.exists():
            shutil.rmtree(source)
        create_source(source, name)
        image = output / f"{name}.xfs.tmp"
        proto = output / "clean.proto"
        try:
            image.unlink(missing_ok=True)
            with image.open("wb") as stream:
                stream.truncate(SIZE)
            digest = hashlib.sha256(name.encode()).hexdigest()
            uuid = f"{digest[:8]}-{digest[8:12]}-{digest[12:16]}-{digest[16:20]}-{digest[20:32]}"
            if name == "clean":
                proto.write_text(f"/dev/null\n0 0\nd--755 0 0\nmarker ---644 0 0 {source / 'marker'}\nlink-local l--777 0 0 marker\nlink-remote l--777 0 0 {'z' * 700}\nnested d--755 0 0\ninner ---644 0 0 {source / 'nested' / 'inner'}\n$\n$\n")
            prototype = proto if name == "clean" else source
            args = [str(tools / "mkfs.xfs"), "-f", "-K", "-b", "size=4096", "-s", "size=512", "-m", f"crc=1,finobt=1,rmapbt=1,reflink=1,inobtcount=1,bigtime=1,metadir=0,uuid={uuid}", "-i", "size=512,attr=2,projid32bit=1,sparse=1,nrext64=1,exchange=1", "-n", "size=4096,version=2,ftype=1,parent=1", "-d", "agcount=4", "-l", "internal,version=2,lazy-count=1", "-p", str(prototype), str(image)]
            command(args, env=env)
            if name == "sparse":
                db = str(tools / "xfs_db")
                inode = command([db, "-r", "-c", "path /extents", "-c", "print v3.inumber u3.bmx", str(image)])
                number = re.search(r"v3.inumber = (\d+)", inode)
                extent = re.search(r"1:\[8192,(\d+),1,0\]", inode)
                if number is None or extent is None:
                    raise RuntimeError(f"unexpected sparse extent layout: {inode}")
                agf = command([db, "-r", "-c", "agf 0", "-c", "print rmaproot rmaplevel", str(image)])
                root = re.search(r"rmaproot = (\d+)", agf)
                if root is None or "rmaplevel = 1" not in agf:
                    raise RuntimeError(f"unexpected sparse reverse map: {agf}")
                tree = command([db, "-r", "-c", f"fsblock {root.group(1)}", "-c", "type rmapbt", "-c", "print recs", str(image)])
                record = re.search(rf"(\d+):\[{extent.group(1)},1,{number.group(1)},8192,0,0,0\]", tree)
                if record is None:
                    raise RuntimeError(f"sparse reverse mapping missing: {tree}")
                change = command([db, "-x", "-c", "path /extents", "-c", "write u3.bmx[1].extentflag 1", "-c", f"fsblock {root.group(1)}", "-c", "type rmapbt", "-c", f"write recs[{record.group(1)}].extentflag 1", str(image)])
                if change.count("extentflag = 1") != 2:
                    raise RuntimeError(f"failed to create unwritten extent: {change}")
            inspection = command([str(tools / "xfs_db"), "-r", "-c", "version", "-c", "sb 0", "-c", "print", str(image)])
            fields = tuple(line.strip() for line in inspection.splitlines() if line.startswith(("versionnum =", "features2 =", "features_compat =", "features_ro_compat =", "features_incompat =", "features_log_incompat =")))
            if len(fields) != 6:
                raise RuntimeError(f"incomplete feature inspection: {inspection}")
            command([str(tools / "xfs_repair"), "-n", str(image)])
            manifest["fixtures"].append({"name": name, "size_bytes": SIZE, "sha256": sha256(image), "features": fields})
            image.replace(output / f"{name}.xfs")
            shutil.rmtree(source)
        finally:
            failure = sys.exception()
            for temporary in (image, proto):
                try:
                    temporary.unlink(missing_ok=True)
                except OSError as cleanup_error:
                    if failure is None:
                        raise
                    failure.add_note(f"cleanup failed for {temporary}: {cleanup_error}")

    clean = manifest["fixtures"][0]
    for name in CORRUPTIONS:
        image = output / f"{name}.xfs"
        temporary = output / f"{name}.xfs.tmp"
        try:
            write_corruption(output / "clean.xfs", temporary, name)
            temporary.replace(image)
        finally:
            failure = sys.exception()
            try:
                temporary.unlink(missing_ok=True)
            except OSError as cleanup_error:
                if failure is None:
                    raise
                failure.add_note(f"cleanup failed for {temporary}: {cleanup_error}")
        features = list(clean["features"])
        if name == "unknown-incompat":
            features = [
                f"features_incompat = {int(field.split('=', 1)[1].strip(), 0) | 0x80000000:#x}"
                if field.startswith("features_incompat =") else field
                for field in features
            ]
        manifest["fixtures"].append({"name": name, "size_bytes": SIZE, "sha256": sha256(image), "features": features})


def write_corruption(source: Path, image: Path, name: str) -> None:
    with source.open("rb") as original, image.open("w+b") as copy:
        while chunk := original.read(65536):
            if any(chunk):
                copy.write(chunk)
            else:
                copy.seek(len(chunk), os.SEEK_CUR)
        copy.truncate(SIZE)
        if name == "bad-superblock-crc":
            copy.seek(224)
            checksum = copy.read(4)
            copy.seek(224)
            copy.write(bytes([checksum[0] ^ 1]) + checksum[1:])
        else:
            offset = 512 if name == "bad-agf-magic" else 0
            checksum_offset = 216 if offset else 224
            copy.seek(offset)
            sector = bytearray(copy.read(512))
            if offset:
                sector[0] ^= 1
            else:
                incompat = struct.unpack_from(">I", sector, 216)[0]
                struct.pack_into(">I", sector, 216, incompat | 0x80000000)
            sector[checksum_offset:checksum_offset + 4] = b"\0" * 4
            struct.pack_into("<I", sector, checksum_offset, crc32c(sector))
            copy.seek(offset)
            copy.write(sector)


def crc32c(data: bytes) -> int:
    crc = 0xffffffff
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82f63b78 if crc & 1 else 0)
    return crc ^ 0xffffffff


def build(repo: Path) -> dict[str, Any]:
    result = command(["docker", "run", "--rm", "--privileged", "-v", f"{repo}:/root/asterinas", "-v", "asterinas-qualification-nix:/nix", "-w", "/root/asterinas", "-e", "PYTHONPATH=/root/asterinas/test/qualification", DEV_IMAGE, "python3", "test/qualification/fixtures/xfs.py", "--container"])
    return json.loads(result)


def check(repo: Path) -> tuple[bool, list[str]]:
    expected = json.loads((repo / MANIFEST_PATH).read_text())
    actual = build(repo)
    failures = []
    for field in ("schema", "revision", "features"):
        if expected.get(field) != actual[field]:
            failures.append(f"{field} drift")
    before = {item["name"]: item for item in expected["fixtures"]}
    after = {item["name"]: item for item in actual["fixtures"]}
    if before.keys() != after.keys():
        failures.append("fixture set drift")
    for name in before.keys() & after.keys():
        for field in ("sha256", "size_bytes", "features"):
            if before[name].get(field) != after[name][field]:
                failures.append(f"{name} {field} drift")
    return not failures, failures


if __name__ == "__main__" and sys.argv[1:] == ["--container"]:
    from fixtures import xfs_dirty

    build_container(Path.cwd())
    xfs_dirty.ensure_all(FIXTURE_DIR)
