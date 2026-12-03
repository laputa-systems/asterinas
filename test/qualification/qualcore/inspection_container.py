# SPDX-License-Identifier: MPL-2.0

import subprocess
import uuid


class InspectionContainer:
    def __init__(self) -> None:
        self.name = "qual-fs-inspect-" + uuid.uuid4().hex
        self.pending = False

    def run(self, command: list[str], *, timeout: int = 120) -> subprocess.CompletedProcess[bytes]:
        self.pending = True
        try:
            result = subprocess.run(command, capture_output=True, check=False, timeout=timeout)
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
