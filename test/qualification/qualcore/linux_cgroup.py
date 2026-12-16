import os
import re
import time
import uuid
from dataclasses import dataclass
from pathlib import Path


BACKEND = "linux-cgroup2"
EMPTY_TIMEOUT_SECONDS = 10.0
_POLL_SECONDS = 0.01
_REQUIRED_INTERFACE = ("cgroup.procs", "cgroup.events", "cgroup.kill")
_MOUNTINFO_ESCAPE = re.compile(r"\\([0-7]{3})")


class CgroupUnavailable(RuntimeError):
    pass


class CgroupError(Exception):
    pass


@dataclass(frozen=True)
class CgroupTeardown:
    killed_pids: tuple[int, ...]
    survivor_pids: tuple[int, ...]
    errors: tuple[str, ...]

    @property
    def proven_empty(self) -> bool:
        return not self.survivor_pids and not self.errors


def unified_cgroup_path(proc_cgroup: str) -> str:
    for line in proc_cgroup.splitlines():
        hierarchy, _, rest = line.partition(":")
        controllers, _, path = rest.partition(":")
        if hierarchy == "0" and controllers == "" and path.startswith("/"):
            return path
    raise CgroupUnavailable("no cgroup v2 membership in /proc/self/cgroup; the host must mount the unified hierarchy")


def cgroup2_directory(mountinfo: str, cgroup_path: str) -> Path:
    for line in mountinfo.splitlines():
        mount, separator, source = line.partition(" - ")
        fields = mount.split()
        if not separator or len(fields) < 5 or source.split()[:1] != ["cgroup2"]:
            continue
        root = _MOUNTINFO_ESCAPE.sub(lambda match: chr(int(match.group(1), 8)), fields[3])
        mount_point = _MOUNTINFO_ESCAPE.sub(lambda match: chr(int(match.group(1), 8)), fields[4])
        if cgroup_path == root or cgroup_path.startswith(root.rstrip("/") + "/"):
            return Path(mount_point, cgroup_path[len(root):].lstrip("/"))
    raise CgroupUnavailable(f"no cgroup2 mount in /proc/self/mountinfo exposes cgroup {cgroup_path}")


def delegated_cgroup() -> tuple[Path, str]:
    try:
        path = unified_cgroup_path(Path("/proc/self/cgroup").read_text(encoding="utf-8"))
        directory = cgroup2_directory(Path("/proc/self/mountinfo").read_text(encoding="utf-8"), path)
    except OSError as error:
        raise CgroupUnavailable(f"cannot read this process's cgroup membership: {error}") from error
    procs = directory / "cgroup.procs"
    if not procs.is_file():
        raise CgroupUnavailable(f"cgroup {path} has no cgroup.procs at {procs}")
    if not os.access(directory, os.W_OK | os.X_OK) or not os.access(procs, os.W_OK):
        raise CgroupUnavailable(
            f"cgroup {path} is not delegated to uid {os.getuid()}: {procs} is not writable; "
            "start run.py inside a cgroup v2 subtree that this user owns"
        )
    return directory, path


def _write(path: Path, data: str) -> None:
    descriptor = os.open(path, os.O_WRONLY | os.O_CLOEXEC)
    try:
        os.write(descriptor, data.encode("ascii"))
    finally:
        os.close(descriptor)


def _raise(error: OSError) -> None:
    raise error


_EXITED_STATES = frozenset({b"Z", b"X"})


def _stat_fields(path: Path) -> list[bytes] | None:
    try:
        return path.read_bytes().rsplit(b")", 1)[1].split()
    except (FileNotFoundError, ProcessLookupError):
        return None
    except OSError as error:
        raise CgroupError(f"cannot read {path}: {error}") from error


def _has_live_thread(pid: int, leader_fields: list[bytes]) -> bool:
    if leader_fields[0] not in _EXITED_STATES:
        return True
    tasks = Path(f"/proc/{pid}/task")
    try:
        with os.scandir(tasks) as entries:
            tids = [entry.name for entry in entries]
    except (FileNotFoundError, ProcessLookupError):
        return False
    except OSError as error:
        raise CgroupError(f"cannot list {tasks}: {error}") from error
    for tid in tids:
        fields = _stat_fields(tasks / tid / "stat")
        if fields is not None and fields[0] not in _EXITED_STATES:
            return True
    return False


def process_is_live(pid: int) -> bool:
    fields = _stat_fields(Path(f"/proc/{pid}/stat"))
    return fields is not None and _has_live_thread(pid, fields)


def live_process_group_members(pgid: int) -> list[int]:
    try:
        with os.scandir("/proc") as entries:
            pids = [int(entry.name) for entry in entries if entry.name.isdigit()]
    except OSError as error:
        raise CgroupError(f"cannot list /proc: {error}") from error
    members: list[int] = []
    for pid in pids:
        fields = _stat_fields(Path(f"/proc/{pid}/stat"))
        if fields is not None and int(fields[2]) == pgid and _has_live_thread(pid, fields):
            members.append(pid)
    return sorted(members)


class RunCgroup:
    def usage(self) -> dict[str, int | None]:
        counters = dict(line.split() for line in (self.directory / "cpu.stat").read_text().splitlines())
        cpu = int(counters["usage_usec"])
        try:
            peak = int((self.directory / "memory.peak").read_text())
        except FileNotFoundError:
            peak = None
        if cpu <= 0 or (peak is not None and peak <= 0):
            raise ValueError("invalid VM cgroup resource counters")
        return {"vm-cpu-us": cpu, "vm-memory-peak-bytes": peak}

    def __init__(self, directory: Path, path: str) -> None:
        self.directory = directory
        self.path = path

    @classmethod
    def create(cls) -> "RunCgroup":
        parent, parent_path = delegated_cgroup()
        name = f"qual-{os.getpid()}-{uuid.uuid4().hex[:12]}"
        directory = parent / name
        try:
            directory.mkdir(mode=0o755)
        except OSError as error:
            raise CgroupUnavailable(f"cannot create a run cgroup under {parent}: {error}") from error
        run_cgroup = cls(directory, parent_path.rstrip("/") + "/" + name)
        missing = [interface for interface in _REQUIRED_INTERFACE if not (directory / interface).is_file()]
        if missing:
            removal_errors = run_cgroup.remove()
            raise CgroupUnavailable(
                f"run cgroup {directory} lacks {', '.join(missing)}; cgroup.kill needs Linux 5.14 or newer"
                + "".join(f"; {error}" for error in removal_errors)
            )
        return run_cgroup

    def adopt(self, pid: int) -> None:
        try:
            _write(self.directory / "cgroup.procs", f"{pid}\n")
            membership = unified_cgroup_path(Path(f"/proc/{pid}/cgroup").read_text(encoding="utf-8"))
        except (OSError, CgroupUnavailable) as error:
            raise CgroupError(f"cannot move pid {pid} into {self.directory}: {error}") from error
        if membership != self.path:
            raise CgroupError(f"pid {pid} is in cgroup {membership}, not {self.path}")

    def members(self) -> list[int]:
        pids: list[int] = []
        for directory, _, _ in os.walk(self.directory, onerror=_raise):
            pids.extend(int(field) for field in (Path(directory) / "cgroup.procs").read_text(encoding="ascii").split())
        return sorted(pids)

    def populated(self) -> bool:
        for line in (self.directory / "cgroup.events").read_text(encoding="ascii").splitlines():
            key, _, value = line.partition(" ")
            if key == "populated" and value in {"0", "1"}:
                return value == "1"
        raise CgroupError(f"{self.directory / 'cgroup.events'} has no populated state")

    def remove(self) -> list[str]:
        errors: list[str] = []
        try:
            directories = [directory for directory, _, _ in os.walk(self.directory, topdown=False, onerror=_raise)]
        except OSError as error:
            return [f"cannot list {self.directory} for removal: {error}"]
        for directory in directories:
            try:
                os.rmdir(directory)
            except OSError as error:
                errors.append(f"cannot remove cgroup {directory}: {error}")
        return errors

    def teardown(self, timeout: float = EMPTY_TIMEOUT_SECONDS) -> CgroupTeardown:
        errors: list[str] = []
        killed: list[int] = []
        survivors: list[int] = []
        try:
            killed = self.members()
        except (OSError, ValueError) as error:
            errors.append(f"cannot list run cgroup members before cgroup.kill: {error}")
        try:
            _write(self.directory / "cgroup.kill", "1")
        except OSError as error:
            errors.append(f"cgroup.kill failed: {error}")
        deadline = time.monotonic() + timeout
        while True:
            try:
                populated = self.populated()
                survivors = self.members()
            except (OSError, ValueError, CgroupError) as error:
                errors.append(f"cannot read run cgroup state: {error}")
                break
            if not populated and not survivors:
                break
            if time.monotonic() >= deadline:
                errors.append(f"run cgroup still holds {survivors} {timeout:g}s after cgroup.kill")
                break
            time.sleep(_POLL_SECONDS)
        if not survivors:
            errors.extend(self.remove())
        return CgroupTeardown(tuple(killed), tuple(survivors), tuple(errors))
