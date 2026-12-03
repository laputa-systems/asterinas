import json
import socket
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any, BinaryIO


class QmpPauseError(RuntimeError):
    pass


def _receive(stream: BinaryIO) -> dict[str, Any]:
    line = stream.readline(65537)
    if not line.endswith(b"\n") or len(line) > 65536:
        raise QmpPauseError("missing or oversized QMP message")
    message = json.loads(line)
    if not isinstance(message, dict):
        raise QmpPauseError("expected a QMP object")
    return message


def _execute(stream: BinaryIO, command: str, events: list[str]) -> dict[str, Any]:
    stream.write(json.dumps({"execute": command, "id": command}).encode() + b"\n")
    stream.flush()
    for _ in range(32):
        message = _receive(stream)
        if "event" in message:
            events.append(message["event"])
            continue
        if message.get("id") != command or not isinstance(message.get("return"), dict):
            raise QmpPauseError(f"QMP {command} failed: {message}")
        return message["return"]
    raise QmpPauseError(f"QMP event limit exceeded waiting for {command}")


def pause_and_resume(endpoint: Path, guest_waiting: Callable[[], bool]) -> dict[str, Any]:
    events: list[str] = []
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(1)
        client.connect(str(endpoint))
        with client.makefile("rwb") as stream:
            if "QMP" not in _receive(stream):
                raise QmpPauseError("missing QMP greeting")
            _execute(stream, "qmp_capabilities", events)
            _execute(stream, "stop", events)
            stopped = _execute(stream, "query-status", events)
            if stopped.get("status") != "paused" or "STOP" not in events or not guest_waiting():
                raise QmpPauseError("VM did not stop while the guest timer was armed")
            start = time.monotonic()
            time.sleep(2)
            elapsed = time.monotonic() - start
            _execute(stream, "cont", events)
            resumed = _execute(stream, "query-status", events)
            if elapsed < 2 or resumed.get("status") != "running" or "RESUME" not in events:
                raise QmpPauseError("VM did not resume after the requested pause")
    return {"events": events, "pause_seconds": elapsed, "stopped": stopped, "resumed": resumed}
