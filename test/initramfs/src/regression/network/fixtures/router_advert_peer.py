#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import socket
import struct
import sys
import time


def checksum(data: bytes) -> int:
    if len(data) % 2:
        data += b"\0"
    value = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while value >> 16:
        value = (value & 65535) + (value >> 16)
    return (~value) & 65535


def read_exact(connection: socket.socket, size: int, deadline: float) -> bytes:
    data = bytearray()
    while len(data) < size:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("router peer deadline expired")
        connection.settimeout(remaining)
        chunk = connection.recv(size - len(data))
        if not chunk:
            raise EOFError("QEMU network socket closed")
        data.extend(chunk)
    return bytes(data)


def main() -> None:
    if len(sys.argv) not in (2, 3) or (len(sys.argv) == 3 and sys.argv[2] != "--duplicate"):
        raise SystemExit("usage: router_advert_peer.py PORT [--duplicate]")
    duplicate = len(sys.argv) == 3
    with socket.socket() as server:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("127.0.0.1", int(sys.argv[1])))
        server.listen(1)
        server.settimeout(30)
        print("ROUTER_ADVERT_PEER_READY", flush=True)
        connection, _ = server.accept()
        with connection:
            deadline = time.monotonic() + 90
            while True:
                length = struct.unpack("!I", read_exact(connection, 4, deadline))[0]
                if not 14 <= length <= 65536:
                    raise ValueError(f"invalid frame length {length}")
                frame = read_exact(connection, length, deadline)
                if len(frame) >= 62 and frame[12:14] == b"\x86\xdd" and frame[20] == 58 and frame[54] == 133:
                    break
            source = socket.inet_pton(socket.AF_INET6, "fe80::2")
            destination = socket.inet_pton(socket.AF_INET6, "ff02::1")
            prefix = socket.inet_pton(socket.AF_INET6, "fd35:1234::")
            icmp = struct.pack("!BBHBBHII", 134, 0, 0, 64, 0, 5, 0, 0)
            icmp += bytes.fromhex("0101525600000002")
            icmp += struct.pack("!BBBBIII16s", 3, 4, 64, 0xc0, 8, 3, 0, prefix)
            pseudo = source + destination + struct.pack("!I3xB", len(icmp), 58)
            icmp = icmp[:2] + struct.pack("!H", checksum(pseudo + icmp)) + icmp[4:]
            ip = struct.pack("!IHBB16s16s", 6 << 28, len(icmp), 58, 255, source, destination)
            packet = bytes.fromhex("33330000000152560000000286dd") + ip + icmp
            connection.sendall(struct.pack("!I", len(packet)) + packet)
            print("ROUTER_ADVERT_PEER_SENT valid=8 preferred=3 router=5", flush=True)
            try:
                while True:
                    length = struct.unpack("!I", read_exact(connection, 4, deadline))[0]
                    if not 14 <= length <= 65536:
                        raise ValueError(f"invalid frame length {length}")
                    frame = read_exact(connection, length, deadline)
                    if not duplicate or len(frame) < 78 or frame[12:14] != b"\x86\xdd":
                        continue
                    ip = frame[14:]
                    if ip[0] >> 4 != 6 or ip[6] != 58 or ip[7] != 255 or ip[40] != 135 or ip[41] != 0:
                        continue
                    payload_len = int.from_bytes(ip[4:6], "big")
                    if payload_len < 24 or len(ip) < 40 + payload_len:
                        continue
                    target = ip[48:64]
                    if target[:8] != prefix[:8]:
                        continue
                    pseudo = ip[8:40] + struct.pack("!I3xB", payload_len, 58)
                    if checksum(pseudo + ip[40:40 + payload_len]) != 0:
                        raise ValueError("DAD solicitation has an invalid checksum")
                    advert = struct.pack("!BBHI16s", 136, 0, 0, 0x20000000, target)
                    advert += bytes.fromhex("0201525600000002")
                    pseudo = target + destination + struct.pack("!I3xB", len(advert), 58)
                    advert = advert[:2] + struct.pack("!H", checksum(pseudo + advert)) + advert[4:]
                    ip_header = struct.pack("!IHBB16s16s", 6 << 28, len(advert), 58, 255, target, destination)
                    packet = bytes.fromhex("33330000000152560000000286dd") + ip_header + advert
                    connection.sendall(struct.pack("!I", len(packet)) + packet)
                    print("ROUTER_ADVERT_PEER_DUPLICATE", flush=True)
                    duplicate = False
            except (EOFError, TimeoutError):
                pass


if __name__ == "__main__":
    main()
