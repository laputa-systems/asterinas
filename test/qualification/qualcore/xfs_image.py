# SPDX-License-Identifier: MPL-2.0

import json
import subprocess
from pathlib import Path

from .evidence import EvidenceBundle
from .filecopy import copy_file
from .lock import DEV_IMAGE


def inspect_xfs_image(repo: Path, bundle: EvidenceBundle, label: str, image: Path) -> int:
    inspection = bundle.work_dir / label
    inspection.mkdir()
    image_hash = bundle.register_file(f"{label}/image.xfs", image)["sha256"]
    clone = inspection / "repair.xfs"
    copy_file(image, clone)
    command = [
        "docker", "run", "--rm", "-v", f"{repo}:/root/asterinas:ro",
        "-v", "asterinas-qualification-nix:/nix", "-w", "/root/asterinas", DEV_IMAGE,
        "sh", "-ceu",
        'result=$(nix-build --no-out-link test/qualification/adapter/xfsprogs.nix); '
        'printf "xfsprogs=%s\\n" "$result" >&2; exec "$result/bin/xfs_repair" -n "$1"',
        "inspection", str(clone.relative_to(repo)),
    ]
    result = subprocess.run(command, capture_output=True, text=True, check=False, timeout=180)
    report = {"image_sha256": image_hash, "argv": command, "returncode": result.returncode,
              "stdout": result.stdout, "stderr": result.stderr}
    bundle.register_artifact(f"{label}/inspection.json", (json.dumps(report, indent=2) + "\n").encode())
    return result.returncode
