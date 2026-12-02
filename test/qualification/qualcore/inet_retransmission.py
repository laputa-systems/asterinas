import hashlib
import json
import os
import socket
import stat
import struct
import tempfile
import threading
import time
from pathlib import Path
from typing import Any


GUEST_ADDRESS = "10.0.2.15"
SLIRP_ADDRESS = "10.0.2.2"
GUESTFWD_PORT = 4444
PAYLOAD = b"ping"
MAX_FRAME_SIZE = 65536
MAX_FRAME_RECORDS = 256
SOCKET_TIMEOUT_SECONDS = 0.2
THREAD_JOIN_SECONDS = 2.0


class InetRetransmissionError(RuntimeError):
    pass


def _recv_exact(sock: socket.socket, length: int, stopping: threading.Event) -> bytes | None:
    data = bytearray()
    while len(data) < length and not stopping.is_set():
        try:
            chunk = sock.recv(length - len(data))
        except TimeoutError:
            continue
        except OSError:
            if stopping.is_set():
                return None
            raise
        if not chunk:
            if data:
                raise EOFError("QEMU redirector stream ended inside a frame")
            return None
        data.extend(chunk)
    if stopping.is_set():
        return None
    return bytes(data)


def _parse_tcp(frame: bytes) -> dict[str, Any] | None:
    if len(frame) < 14:
        return None
    ether_type = struct.unpack_from("!H", frame, 12)[0]
    offset = 14
    if ether_type == 0x8100 and len(frame) >= 18:
        ether_type = struct.unpack_from("!H", frame, 16)[0]
        offset = 18
    if ether_type != 0x0800 or len(frame) < offset + 20:
        return None
    version_ihl = frame[offset]
    if version_ihl >> 4 != 4:
        return None
    ip_header_len = (version_ihl & 0x0F) * 4
    total_len = struct.unpack_from("!H", frame, offset + 2)[0]
    if ip_header_len < 20 or total_len < ip_header_len + 20:
        return None
    if frame[offset + 9] != 6:
        return None
    tcp_offset = offset + ip_header_len
    tcp_header_len = (frame[tcp_offset + 12] >> 4) * 4
    ip_end = min(offset + total_len, len(frame))
    if tcp_header_len < 20 or tcp_offset + tcp_header_len > ip_end:
        return None
    src_address = socket.inet_ntoa(frame[offset + 12:offset + 16])
    dst_address = socket.inet_ntoa(frame[offset + 16:offset + 20])
    src_port, dst_port, seq, ack = struct.unpack_from("!HHII", frame, tcp_offset)
    payload = frame[tcp_offset + tcp_header_len:ip_end]
    return {
        "src": src_address,
        "dst": dst_address,
        "sport": src_port,
        "dport": dst_port,
        "seq": seq,
        "ack": ack,
        "flags": frame[tcp_offset + 13],
        "payload": payload,
    }


def _private_socket_root() -> Path:
    root = Path.home() / ".s"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    metadata = root.stat(follow_symlinks=False)
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_mode & 0o022:
        raise InetRetransmissionError(f"unsafe UNIX socket root: {root}")
    return root


class InetRetransmissionFixture:
    """Local slirp guestfwd echo and exact-frame retransmission fixture."""

    def __init__(self) -> None:
        self._directory = Path(tempfile.mkdtemp(prefix="lc33-", dir=_private_socket_root()))
        self._directory.chmod(0o700)
        self._paths = {
            "service": self._directory / "s",
            "redirector_in": self._directory / "i",
            "redirector_out": self._directory / "o",
        }
        self._listeners: dict[str, socket.socket] = {}
        self._listener_inodes: dict[str, int] = {}
        self._connections: list[socket.socket] = []
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._worker_errors: list[str] = []
        self._trace: list[dict[str, Any]] = []
        self._accepted = {"service": 0, "redirector_in": 0, "redirector_out": 0}
        self._frame_count = 0
        self._forwarded_count = 0
        self._drop_record: dict[str, Any] | None = None
        self._dropped_key: tuple[Any, ...] | None = None
        self._retransmission_count = 0
        self._received = bytearray()
        self._echoed = bytearray()
        self._closed = False

        try:
            for name, path in self._paths.items():
                listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                listener.bind(str(path))
                listener.listen(1)
                listener.settimeout(SOCKET_TIMEOUT_SECONDS)
                self._listeners[name] = listener
                self._listener_inodes[name] = path.lstat().st_ino
        except BaseException:
            self.close()
            raise

        self._threads = [
            threading.Thread(target=self._service_worker, name="inet-guestfwd-echo", daemon=True),
            threading.Thread(target=self._relay_worker, name="inet-frame-relay", daemon=True),
        ]

    @property
    def qemu_network_args(self) -> tuple[str, ...]:
        service = str(self._paths["service"])
        redirector_in = str(self._paths["redirector_in"])
        redirector_out = str(self._paths["redirector_out"])
        return (
            "-netdev",
            f"user,id=net0,restrict=on,guestfwd=tcp:{SLIRP_ADDRESS}:{GUESTFWD_PORT}-chardev:lc33-service",
            "-device",
            "virtio-net-pci,netdev=net0,mac=52:54:00:6c:33:01,disable-legacy=on,disable-modern=off",
            "-chardev",
            f"socket,id=lc33-service,path={service},server=off,wait=off",
            "-chardev",
            f"socket,id=lc33-in,path={redirector_in},server=off,wait=off",
            "-chardev",
            f"socket,id=lc33-out,path={redirector_out},server=off,wait=off",
            "-object",
            "filter-redirector,id=lc33-loss,netdev=net0,queue=rx,indev=lc33-in,outdev=lc33-out",
        )

    def start(self) -> None:
        if self._closed:
            raise InetRetransmissionError("cannot start a closed retransmission fixture")
        try:
            for thread in self._threads:
                thread.start()
        except BaseException:
            self.close()
            raise

    def _accept(self, name: str) -> socket.socket | None:
        listener = self._listeners[name]
        while not self._stop.is_set():
            try:
                connection, _ = listener.accept()
            except TimeoutError:
                continue
            except OSError:
                if self._stop.is_set():
                    return None
                raise
            connection.settimeout(SOCKET_TIMEOUT_SECONDS)
            with self._lock:
                if self._stop.is_set():
                    connection.close()
                    return None
                self._connections.append(connection)
                self._accepted[name] += 1
            return connection
        return None

    def _service_worker(self) -> None:
        try:
            connection = self._accept("service")
            if connection is None:
                return
            while not self._stop.is_set():
                try:
                    data = connection.recv(4096)
                except TimeoutError:
                    continue
                if not data:
                    return
                with self._lock:
                    if len(self._received) + len(data) > 4096:
                        self._worker_errors.append("guestfwd receipt exceeded 4096 bytes")
                        return
                    self._received.extend(data)
                connection.sendall(data)
                with self._lock:
                    self._echoed.extend(data)
        except OSError as error:
            if not self._stop.is_set():
                self._add_error(f"guestfwd echo: {type(error).__name__}: {error}")

    def _relay_worker(self) -> None:
        try:
            outgoing = self._accept("redirector_out")
            incoming = self._accept("redirector_in")
            if outgoing is None or incoming is None:
                return
            while not self._stop.is_set():
                prefix = _recv_exact(outgoing, 4, self._stop)
                if prefix is None:
                    return
                frame_length = struct.unpack("!I", prefix)[0]
                if frame_length < 14 or frame_length > MAX_FRAME_SIZE:
                    raise InetRetransmissionError(f"invalid QEMU frame length {frame_length}")
                frame = _recv_exact(outgoing, frame_length, self._stop)
                if frame is None:
                    return
                with self._lock:
                    self._frame_count += 1
                    if self._frame_count > MAX_FRAME_RECORDS:
                        self._worker_errors.append("frame trace exceeded its bounded record count")
                        return
                    record = self._frame_record(self._frame_count, frame)
                    self._trace.append(record)
                    packet = _parse_tcp(frame)
                    key = None
                    if packet is not None and self._is_test_payload(packet):
                        key = (packet["src"], packet["dst"], packet["sport"], packet["dport"], packet["seq"], packet["payload"])
                        if self._drop_record is None:
                            self._drop_record = record
                            self._dropped_key = key
                            record["decision"] = "drop-first-test-payload"
                        elif key == self._dropped_key:
                            self._retransmission_count += 1
                            record["tcp"]["retransmission_of_dropped"] = True
                    dropped = record["decision"] == "drop-first-test-payload"
                if dropped:
                    continue
                incoming.sendall(struct.pack("!I", frame_length) + frame)
                with self._lock:
                    self._forwarded_count += 1
        except (EOFError, OSError) as error:
            if not self._stop.is_set():
                self._add_error(f"frame relay: {type(error).__name__}: {error}")
        except BaseException as error:
            if not self._stop.is_set():
                self._add_error(f"frame relay: {type(error).__name__}: {error}")

    def _add_error(self, message: str) -> None:
        with self._lock:
            self._worker_errors.append(message)

    @staticmethod
    def _is_test_payload(packet: dict[str, Any]) -> bool:
        return (
            packet["src"] == GUEST_ADDRESS
            and packet["dst"] == SLIRP_ADDRESS
            and packet["dport"] == GUESTFWD_PORT
            and packet["payload"] == PAYLOAD
        )

    @staticmethod
    def _frame_record(index: int, frame: bytes) -> dict[str, Any]:
        record: dict[str, Any] = {
            "index": index,
            "frame_length": len(frame),
            "frame_sha256": hashlib.sha256(frame).hexdigest(),
            "decision": "forward",
        }
        packet = _parse_tcp(frame)
        if packet is not None:
            record["tcp"] = {
                "src": packet["src"],
                "dst": packet["dst"],
                "sport": packet["sport"],
                "dport": packet["dport"],
                "seq": packet["seq"],
                "ack": packet["ack"],
                "flags": packet["flags"],
                "payload_length": len(packet["payload"]),
                "payload_sha256": hashlib.sha256(packet["payload"]).hexdigest(),
            }
        return record

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._stop.set()
        with self._lock:
            connections = list(self._connections)
        for connection in connections:
            try:
                connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            connection.close()
        for listener in self._listeners.values():
            listener.close()
        for thread in getattr(self, "_threads", []):
            if thread.ident is not None:
                thread.join(timeout=THREAD_JOIN_SECONDS)
                if thread.is_alive():
                    self._add_error(f"worker did not stop within {THREAD_JOIN_SECONDS}s: {thread.name}")
        for name, path in self._paths.items():
            try:
                metadata = path.lstat()
            except FileNotFoundError:
                continue
            if (
                not stat.S_ISSOCK(metadata.st_mode)
                or metadata.st_uid != os.getuid()
                or metadata.st_ino != self._listener_inodes.get(name)
            ):
                self._add_error(f"refused to remove changed or non-socket fixture path: {path}")
                continue
            path.unlink()
        try:
            self._directory.rmdir()
        except OSError as error:
            self._add_error(f"fixture directory cleanup failed: {error}")

    def receipt(self) -> dict[str, Any]:
        with self._lock:
            received = bytes(self._received)
            echoed = bytes(self._echoed)
            trace = list(self._trace)
            errors = list(self._worker_errors)
            drop_record = None if self._drop_record is None else dict(self._drop_record)
            return {
                "guestfwd_received_hex": received.hex(),
                "guestfwd_received_length": len(received),
                "guestfwd_received_sha256": hashlib.sha256(received).hexdigest(),
                "guestfwd_echoed_hex": echoed.hex(),
                "guestfwd_echoed_length": len(echoed),
                "frame_count": self._frame_count,
                "forwarded_frame_count": self._forwarded_count,
                "service_connection_count": self._accepted["service"],
                "redirector_in_connection_count": self._accepted["redirector_in"],
                "redirector_out_connection_count": self._accepted["redirector_out"],
                "dropped_frame_count": sum(record["decision"] == "drop-first-test-payload" for record in trace),
                "dropped_frame": drop_record,
                "matching_retransmission_count": self._retransmission_count,
                "worker_errors": errors,
            }

    def trace_bytes(self) -> bytes:
        with self._lock:
            records = list(self._trace)
        return b"".join((json.dumps(record, sort_keys=True) + "\n").encode() for record in records)

    def validate(self) -> dict[str, Any]:
        result = self.receipt()
        expected_hex = PAYLOAD.hex()
        if result["guestfwd_received_hex"] != expected_hex:
            raise InetRetransmissionError("guestfwd did not receive the exact test payload exactly once")
        if result["guestfwd_received_length"] != len(PAYLOAD):
            raise InetRetransmissionError("guestfwd received an unexpected payload length")
        if result["guestfwd_echoed_hex"] != expected_hex or result["guestfwd_echoed_length"] != len(PAYLOAD):
            raise InetRetransmissionError("guestfwd did not echo the exact payload exactly once")
        if (
            result["service_connection_count"] != 1
            or result["redirector_in_connection_count"] != 1
            or result["redirector_out_connection_count"] != 1
        ):
            raise InetRetransmissionError("fixture did not observe exactly one connection on each local socket")
        if result["dropped_frame_count"] != 1 or result["matching_retransmission_count"] != 1:
            raise InetRetransmissionError("expected exactly one matching frame drop and one retransmission")
        if result["frame_count"] < 5 or result["forwarded_frame_count"] != result["frame_count"] - 1:
            raise InetRetransmissionError("frame relay trace is incomplete or does not account for one dropped frame")
        if result["worker_errors"]:
            raise InetRetransmissionError("fixture worker or cleanup failure: " + "; ".join(result["worker_errors"]))
        dropped = result["dropped_frame"]
        if not isinstance(dropped, dict) or dropped.get("decision") != "drop-first-test-payload":
            raise InetRetransmissionError("fixture did not retain the intentionally dropped test frame")
        return result


def frame_trace_artifact(fixture: InetRetransmissionFixture) -> bytes:
    return fixture.trace_bytes()
