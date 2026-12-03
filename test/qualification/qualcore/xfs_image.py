# SPDX-License-Identifier: MPL-2.0

import io
import json
from pathlib import Path

from .evidence import EvidenceBundle
from .filecopy import copy_file
from .inspection_container import InspectionContainer
from .lock import DEV_IMAGE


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
