import fcntl
import os
import re
import subprocess
import tempfile
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from .filecopy import copy_file
from .adapter import initialize_blklogwrites
from .qmp_pause import QmpPauseError, pause_and_resume
from .supervisor import SupervisedResult, Supervisor


QEMU_ACCEL_ARGS = ("-accel", "tcg", "-machine", "q35", "-cpu", "max", "-smp", "2", "-m", "1024", "-no-reboot")
BASE_CMDLINE = "console=ttyS0 panic=-1"
ASTERINAS_CMDLINE = "console=ttyS0 earlycon loglevel=error panic=-1"


class QemuError(Exception):
    pass


@dataclass(frozen=True)
class AdapterDisk:
    image: Path
    write_log: Path
    blkdebug_config: Path
    serial: str
    write_cache: bool = True
    nvme_atomic: bool = False
    read_only: bool = False


@dataclass(frozen=True)
class QemuExecution:
    label: str
    command: tuple[str, ...]
    result: SupervisedResult
    qual_log: Path
    console_log: Path
    duration_seconds: float
    adapter_disk: AdapterDisk | None = None
    pause_receipt: dict | None = None


def qemu_version(qemu_path: Path) -> str:
    try:
        completed = subprocess.run([str(qemu_path), "--version"], capture_output=True, text=True, timeout=5, check=False)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise QemuError(f"qemu version probe failed: {error}") from error
    if completed.returncode != 0:
        raise QemuError(f"qemu version probe exited {completed.returncode}: {completed.stderr.strip()}")
    first = completed.stdout.splitlines()[0] if completed.stdout.splitlines() else ""
    match = re.search(r"version\s+([0-9]+(?:\.[0-9]+)+)", first)
    if not match:
        raise QemuError(f"qemu version output is unrecognized: {first!r}")
    return match.group(1)


def resolve_qemu_path(path: Path) -> Path:
    return Path(os.path.realpath(path))


def qemu_command(
    qemu_path: Path,
    kernel: Path,
    initramfs: Path,
    qual_log: Path,
    run_id: str,
    nonce: str,
    manifest_hash: str,
    payload_hash: str,
    control: str = "none",
    case_id: str = "core.selfcheck",
    adapter_disk: AdapterDisk | None = None,
    isolated_network: bool = False,
    kernel_kind: str = "linux",
    network_args_override: tuple[str, ...] | None = None,
    scratch_disk: Path | None = None,
) -> tuple[str, ...]:
    base_cmdline = ASTERINAS_CMDLINE if kernel_kind == "asterinas" else BASE_CMDLINE
    cmdline = (
        f"{base_cmdline} qual.run_id={run_id} qual.nonce={nonce} "
        f"qual.manifest_hash={manifest_hash} qual.payload_hash={payload_hash} "
        f"qual.control={control} qual.case_id={case_id}"
    )
    network_args: tuple[str, ...]
    if network_args_override is not None:
        if isolated_network:
            raise QemuError("network args override cannot be combined with the isolated adapter hub")
        network_args = tuple(network_args_override)
    elif isolated_network:
        network_args = (
            "-netdev",
            "hubport,id=net0,hubid=0",
            "-device",
            "virtio-net-pci,netdev=net0,mac=52:54:00:6c:06:01",
        )
    else:
        network_args = ("-nic", "none")
    disk_args: tuple[str, ...] = ()
    if adapter_disk is not None:
        serial_argument = f",serial={adapter_disk.serial}" if adapter_disk.serial else ""
        write_cache_argument = "on" if adapter_disk.write_cache else "off"
        image = adapter_disk.image.resolve()
        write_log = adapter_disk.write_log.resolve()
        config = adapter_disk.blkdebug_config.resolve()
        read_only = ",read-only=on" if adapter_disk.read_only else ""
        if adapter_disk.nvme_atomic:
            disk_devices = (
                "-device", f"nvme,id=adapter-controller{serial_argument}",
                "-device", "nvme-ns,bus=adapter-controller,nsid=1,drive=adapter-disk,atomic.nawun=1,atomic.nawupf=1",
            )
        else:
            disk_devices = (
                "-device",
                f"virtio-blk-pci,drive=adapter-disk{serial_argument},write-cache={write_cache_argument},disable-legacy=on,disable-modern=off,queue-size=64,num-queues=1,request-merging=off,backend_defaults=off,discard=off,write-zeroes=off,event_idx=off,indirect_desc=off,queue_reset=off",
            )
        disk_args = (
            "-blockdev",
            f"node-name=adapter-file,driver=file,filename={image},cache.direct=off,cache.no-flush=off",
            "-blockdev",
            "node-name=adapter-raw,driver=raw,file=adapter-file",
            "-blockdev",
            f"node-name=adapter-log-file,driver=file,filename={write_log},cache.direct=off,cache.no-flush=off",
            "-blockdev",
            "node-name=adapter-logged,driver=blklogwrites,file=adapter-raw,log=adapter-log-file,log-append=on,log-super-update-interval=1",
            "-blockdev",
            f"node-name=adapter-disk,driver=blkdebug,image=adapter-logged,config={config}{read_only}",
            *disk_devices,
        )
    if scratch_disk is not None:
        disk_args += (
            "-blockdev", f"node-name=suite-scratch-file,driver=file,filename={scratch_disk.resolve()}",
            "-blockdev", "node-name=suite-scratch,driver=raw,file=suite-scratch-file",
        )
        if adapter_disk is not None and adapter_disk.nvme_atomic:
            disk_args += (
                "-device", "nvme,id=suite-scratch-controller,serial=vxfsscratch",
                "-device", "nvme-ns,bus=suite-scratch-controller,nsid=1,drive=suite-scratch,atomic.nawun=1,atomic.nawupf=1",
            )
        else:
            disk_args += ("-device", "virtio-blk-pci,drive=suite-scratch,serial=vxfsscratch,disable-legacy=on")
    machine_args = list(QEMU_ACCEL_ARGS)
    if case_id.startswith("ext4.suite-"):
        machine_args[machine_args.index("-m") + 1] = "2048"
    if case_id == "memory.ext2-clean-page-pressure":
        machine_args[machine_args.index("-m") + 1] = "256"
    return tuple(
        str(item)
        for item in (
            qemu_path,
            *machine_args,
            "-display",
            "none",
            "-monitor",
            "none",
            *network_args,
            "-serial",
            "stdio",
            "-serial",
            f"file:{qual_log}",
            *disk_args,
            "-kernel",
            kernel,
            "-initrd",
            initramfs,
            "-append",
            cmdline,
        )
    )


class VmExclusion:
    def __init__(self, lock_path: Path) -> None:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
        self.lock_path = lock_path
        self.handle = None

    def __enter__(self) -> "VmExclusion":
        self.handle = open(self.lock_path, "a+b")
        try:
            fcntl.flock(self.handle.fileno(), fcntl.LOCK_EX)
        except BaseException:
            self.handle.close()
            self.handle = None
            raise
        self.handle.seek(0)
        self.handle.truncate()
        self.handle.write(f"pid={os.getpid()} acquired_at={time.time()}\n".encode("ascii"))
        self.handle.flush()
        return self

    def __exit__(self, exc_type, exc, traceback) -> None:
        if self.handle is not None:
            try:
                self.handle.seek(0)
                self.handle.truncate()
                fcntl.flock(self.handle.fileno(), fcntl.LOCK_UN)
            finally:
                self.handle.close()
                self.handle = None


def run_qemu(
    qemu_path: Path,
    kernel: Path,
    initramfs: Path,
    work_dir: Path,
    label: str,
    run_id: str,
    nonce: str,
    manifest_hash: str,
    payload_hash: str,
    deadline: float,
    output_budget: int,
    control: str = "none",
    silence_timeout: float | None = None,
    case_id: str = "core.selfcheck",
    adapter_image: Path | None = None,
    adapter_serial: str = "qual-lc06-adapter",
    adapter_write_through: bool = False,
    adapter_nvme_atomic: bool = False,
    adapter_read_only: bool = False,
    isolated_network: bool = False,
    inject_read_errors: bool = False,
    inject_writeback_eio: bool = False,
    inject_flush_eio: bool = False,
    inject_stalled_write: bool = False,
    kernel_kind: str = "linux",
    power_cut_on_result: Callable[[bytes], bool] | None = None,
    network_args_override: tuple[str, ...] | None = None,
    pause_when_waiting: Callable[[bytes], bool] | None = None,
    scratch_image: Path | None = None,
) -> QemuExecution:
    vm_dir = work_dir / label
    vm_dir.mkdir(mode=0o700, parents=True, exist_ok=False)
    qual_log = vm_dir / "qual.log"
    console_log = vm_dir / "console.log"
    adapter_disk = None
    if adapter_image is not None:
        disk_image = vm_dir / "adapter-disk.img"
        copy_file(adapter_image, disk_image)
        write_log = vm_dir / "blklogwrites.log"
        initialize_blklogwrites(write_log)
        blkdebug_config = vm_dir / "blkdebug.conf"
        if inject_read_errors:
            blkdebug_config.write_text('[inject-error]\nevent = "none"\niotype = "read"\nerrno = "5"\n', encoding="utf-8")
        elif inject_stalled_write:
            blkdebug_config.write_text(
                '[inject-error]\nevent = "none"\niotype = "write"\nsector = "30720"\n'
                'errno = "5"\ndelay-ns = "45000000000"\n',
                encoding="utf-8",
            )
        elif inject_flush_eio:
            blkdebug_config.write_text(
                '[inject-error]\nevent = "none"\niotype = "flush"\nerrno = "5"\n',
                encoding="utf-8",
            )
        elif inject_writeback_eio:
            # sector 1104 is the first 512-byte sector of ext2 block 138, the
            # data block of /marker.txt in the pinned adapter fixture.
            blkdebug_config.write_text(
                '[inject-error]\nevent = "none"\niotype = "write"\nerrno = "5"\nsector = "1104"\n',
                encoding="utf-8",
            )
        else:
            blkdebug_config.write_text("", encoding="utf-8")
        adapter_disk = AdapterDisk(
            disk_image, write_log, blkdebug_config, adapter_serial,
            write_cache=not adapter_write_through, nvme_atomic=adapter_nvme_atomic,
            read_only=adapter_read_only,
        )
    scratch_disk = None
    if scratch_image is not None:
        scratch_disk = vm_dir / "scratch-disk.img"
        copy_file(scratch_image, scratch_disk)
    command = qemu_command(
        qemu_path,
        kernel,
        initramfs,
        qual_log,
        run_id,
        nonce,
        manifest_hash,
        payload_hash,
        control,
        case_id,
        adapter_disk,
        isolated_network,
        kernel_kind,
        network_args_override,
        scratch_disk=scratch_disk,
    )
    started = time.monotonic()

    def read_result() -> bytes:
        try:
            with qual_log.open("rb") as stream:
                data = stream.read(output_budget + 1)
        except FileNotFoundError:
            return b""
        if len(data) > output_budget:
            raise QemuError("dedicated serial log exceeds the result budget")
        return data

    def should_cut_power() -> bool:
        return power_cut_on_result is not None and power_cut_on_result(read_result())

    pause_receipt = None

    def execute(poll_guest: Callable[[], None] | None = None) -> SupervisedResult:
        return Supervisor().run(
            list(command),
            timeout=deadline,
            output_budget=output_budget,
            log_path=console_log,
            silence_timeout=silence_timeout,
            should_cut_power=should_cut_power if power_cut_on_result is not None else None,
            poll_guest=poll_guest,
        )

    if pause_when_waiting is None:
        result = execute()
    else:
        scratch = Path(".work/tmp")
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="qmp-") as directory:
            endpoint = Path(os.path.relpath(directory)) / "monitor"
            command += ("-qmp", f"unix:{endpoint},server=on,wait=off")

            def guest_waiting() -> bool:
                return pause_when_waiting(read_result())

            def poll_pause() -> None:
                nonlocal pause_receipt
                if pause_receipt is None and guest_waiting():
                    try:
                        pause_receipt = pause_and_resume(endpoint, guest_waiting)
                    except (OSError, ValueError, QmpPauseError) as error:
                        raise QemuError(f"QMP pause/resume failed: {error}") from error

            result = execute(poll_pause)
    return QemuExecution(
        label=label,
        command=command,
        result=result,
        qual_log=qual_log,
        console_log=console_log,
        duration_seconds=time.monotonic() - started,
        adapter_disk=adapter_disk,
        pause_receipt=pause_receipt,
    )
