# SPDX-License-Identifier: MPL-2.0

import base64
import json
import re
import shutil
import subprocess
import uuid
from pathlib import Path

from .filecopy import copy_file
from .evidence import EvidenceBundle
from .lock import DEV_IMAGE
from .util import sha256_bytes


class InspectionContainer:
    def __init__(self) -> None:
        self.name = "qual-ext4-inspect-" + uuid.uuid4().hex
        self.pending = False

    def run(self, command: list[str]) -> subprocess.CompletedProcess[bytes]:
        self.pending = True
        try:
            result = subprocess.run(command, capture_output=True, check=False, timeout=120)
        except BaseException as error:
            try:
                cleanup = subprocess.run(
                    ["docker", "rm", "-f", self.name], capture_output=True, check=False, timeout=15,
                )
                stderr = cleanup.stderr.decode("utf-8", errors="replace").strip()
                if cleanup.returncode != 0 and "no such container" not in stderr.lower():
                    raise RuntimeError(f"container removal exited {cleanup.returncode}: {stderr}")
                self.pending = False
            except BaseException as cleanup_error:
                error.add_note(f"inspection container {self.name} cleanup failed: {cleanup_error}")
            raise
        self.pending = False
        return result


def inspect_ext_image(
    repo: Path, bundle: EvidenceBundle, label: str, image: Path, *, debugfs_command: str = "cat /marker.txt",
) -> tuple[int, bytes]:
    inspection = bundle.work_dir / label
    inspection.mkdir()
    image_hash = bundle.register_file(f"{label}/image.img", image)["sha256"]
    tools: list[dict[str, object]] = []
    results: list[subprocess.CompletedProcess[bytes]] = []
    for tool, args in (
        ("dumpe2fs", ["-h"]),
        ("e2fsck", ["-fn"]),
        ("debugfs", ["-R", debugfs_command]),
    ):
        clone = inspection / f"{tool}.img"
        copy_file(image, clone)
        container = InspectionContainer()
        command = [
            "docker", "run", "--rm", "--name", container.name, "-v", f"{repo}:/root/asterinas:ro",
            "-v", "asterinas-qualification-nix:/nix", "-w", "/root/asterinas", DEV_IMAGE,
            "sh", "-ceu",
            'result=$(nix-build --no-out-link test/qualification/adapter/e2fsprogs.nix); '
            'printf "e2fsprogs=%s\\n" "$result" >&2; tool=$1; shift; exec "$result/bin/$tool" "$@"',
            "inspection", tool, *args, str(clone.relative_to(repo)),
        ]
        result = container.run(command)
        tools.append({
            "argv": command,
            "returncode": result.returncode,
            "stdout_base64": base64.b64encode(result.stdout).decode("ascii"),
            "stderr": result.stderr.decode("utf-8", errors="replace"),
        })
        results.append(result)
    report = {"image_sha256": image_hash, "tools": tools}
    bundle.register_artifact(f"{label}/inspection.json", (json.dumps(report, indent=2) + "\n").encode())
    geometry, fsck, readback = results
    if fsck.returncode not in {0, 4, 12} or readback.returncode != 0:
        raise ValueError(f"{label}: image inspection failed to run (fsck {fsck.returncode}, debugfs {readback.returncode})")
    if fsck.returncode == 0 and geometry.returncode != 0:
        raise ValueError(f"{label}: dumpe2fs failed to read a clean image")
    return fsck.returncode, readback.stdout


def inspect_ext_directory(
    repo: Path, bundle: EvidenceBundle, label: str, image: Path,
) -> tuple[int, list[bytes]]:
    inspection = bundle.work_dir / label
    inspection.mkdir()
    image_hash = bundle.register_file(f"{label}/image.img", image)["sha256"]
    scratch = inspection / "output"
    scratch.mkdir()
    clone = inspection / "inspection.img"
    container: InspectionContainer | None = None
    try:
        copy_file(image, clone)
        commands = (
            ("dumpe2fs", ["-h"]),
            ("e2fsck", ["-fn"]),
            ("debugfs", ["-R", "cat /marker.txt"]),
            ("debugfs", ["-R", "stat /subdir"]),
            ("debugfs", ["-R", "stat /subdir/data.txt"]),
            ("debugfs", ["-R", "stat /renamed.txt"]),
            ("debugfs", ["-R", "cat /subdir/data.txt"]),
        )
        tools: list[dict[str, object]] = []
        results: list[subprocess.CompletedProcess[bytes]] = []
        for tool, args in commands:
            shell = (
                'result=$(nix-build --no-out-link test/qualification/adapter/e2fsprogs.nix); '
                'printf "e2fsprogs=%s\\n" "$result" >&2; tool=$1; shift; '
            )
            if tool == "debugfs":
                shell += (
                    'output=$(mktemp /inspection-work/output.XXXXXX); trap \'rm "$output"\' 0; '
                    'ulimit -f 16; "$result/bin/$tool" "$@" >"$output"; head -c 4097 "$output"'
                )
            else:
                shell += 'exec "$result/bin/$tool" "$@"'
            container = InspectionContainer()
            command = [
                "docker", "run", "--rm", "--name", container.name, "-v", f"{repo}:/root/asterinas:ro",
                "-v", f"{clone}:/inspection.img:ro", "-v", f"{scratch}:/inspection-work",
                "-v", "asterinas-qualification-nix:/nix",
                "-w", "/root/asterinas", DEV_IMAGE, "sh", "-ceu", shell,
                "inspection", tool, *args, "/inspection.img",
            ]
            result = container.run(command)
            tools.append({
                "argv": command, "returncode": result.returncode,
                "stdout_base64": base64.b64encode(result.stdout).decode("ascii"),
                "stderr": result.stderr.decode("utf-8", errors="replace"),
            })
            results.append(result)
    except BaseException as error:
        if container is None or not container.pending:
            try:
                shutil.rmtree(scratch)
            except OSError as cleanup_error:
                error.add_note(f"inspection scratch cleanup failed: {cleanup_error}")
        raise
    shutil.rmtree(scratch)
    bundle.register_artifact(
        f"{label}/inspection.json", (json.dumps({"image_sha256": image_hash, "tools": tools}, indent=2) + "\n").encode(),
    )
    geometry, fsck, *readbacks = results
    if fsck.returncode not in {0, 4, 12} or any(result.returncode != 0 for result in readbacks):
        raise ValueError(f"{label}: image inspection failed to run (fsck {fsck.returncode})")
    if fsck.returncode == 0 and geometry.returncode != 0:
        raise ValueError(f"{label}: dumpe2fs failed to read a clean image")
    if any(len(result.stdout) > 4096 for result in readbacks):
        raise ValueError(f"{label}: debugfs output exceeds 4096 bytes")
    return fsck.returncode, [result.stdout for result in readbacks]


def retained_directory_failures(directory: bytes, original: bytes, alias: bytes, contents: bytes) -> list[str]:
    def metadata(output: bytes) -> tuple[int, bytes, int, int] | None:
        match = re.search(rb"Inode:\s*(\d+)\s+Type:\s*(\w+)\s+Mode:\s*(0?[0-7]+)", output)
        links = re.search(rb"Links:\s*(\d+)", output)
        if not match or not links:
            return None
        return int(match[1]), match[2], int(match[3], 8), int(links[1])

    failures = []
    directory_stat, original_stat, alias_stat = map(metadata, (directory, original, alias))
    if directory_stat is None or directory_stat[1:3] != (b"directory", 0o750):
        failures.append("e2fsprogs retained directory type or mode differs")
    if original_stat is None or alias_stat is None:
        failures.append("e2fsprogs retained file or alias is missing")
    else:
        if original_stat[1:3] != (b"regular", 0o640) or alias_stat[1:3] != (b"regular", 0o640):
            failures.append("e2fsprogs retained file type or mode differs")
        if original_stat[0] != alias_stat[0] or original_stat[3] != 2 or alias_stat[3] != 2:
            failures.append("e2fsprogs retained names do not have one inode and two links")
    if contents != b"lc21-dir\n":
        failures.append("e2fsprogs retained file contents differ")
    return failures


def verify_pinned_replay(
    repo: Path, bundle: EvidenceBundle, label: str, *, seed: Path, log: Path, expected: Path, cut: int,
) -> bool:
    if cut < 1:
        raise ValueError("replay-log requires at least one record in the cut")
    replay = bundle.work_dir / f"{label}-pinned-replay.img"
    copy_file(seed, replay)
    command = [
        "docker", "run", "--rm", "-v", f"{repo}:/root/asterinas:ro", "-v", f"{replay}:/replay.img",
        "-v", "asterinas-qualification-nix:/nix", "-w", "/root/asterinas", DEV_IMAGE,
        "sh", "-ceu",
        'result=$(nix-build --no-out-link test/qualification/adapter/replay-log.nix); '
        'printf "replay-log=%s\\n" "$result" >&2; '
        'exec "$result/bin/replay-log" --log "$1" --limit "$2" --replay /replay.img',
        "replay", str(log.relative_to(repo)), str(cut),
    ]
    result = subprocess.run(command, capture_output=True, text=True, check=False, timeout=120)
    actual_hash = sha256_bytes(replay.read_bytes())
    expected_hash = sha256_bytes(expected.read_bytes())
    report = {
        "argv": command, "returncode": result.returncode, "stdout": result.stdout, "stderr": result.stderr,
        "cut_after_records": cut, "replay_sha256": actual_hash, "expected_sha256": expected_hash,
    }
    bundle.register_artifact(f"{label}/pinned-replay.json", (json.dumps(report, indent=2) + "\n").encode())
    return result.returncode == 0 and actual_hash == expected_hash
