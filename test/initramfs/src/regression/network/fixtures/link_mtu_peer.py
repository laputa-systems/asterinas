#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
import sys
import socket
import struct
import time


def checksum(data: bytes) -> int:
    if len(data) % 2:
        data += b"\0"
    total = sum(struct.unpack(f"!{len(data) // 2}H", data))
    while total >> 16:
        total = (total & 65535) + (total >> 16)
    return (~total) & 65535


def receive_exact(connection: socket.socket, size: int, deadline: float) -> bytes:
    data = bytearray()
    while len(data) < size:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("peer deadline expired")
        connection.settimeout(remaining)
        chunk = connection.recv(size - len(data))
        if not chunk:
            raise EOFError("QEMU network socket closed")
        data.extend(chunk)
    return bytes(data)


def send_frame(connection: socket.socket, frame: bytes) -> None:
    connection.sendall(struct.pack("!I", len(frame)) + frame)


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: link_mtu_peer.py PORT")
    guest_mac = bytes.fromhex("5254006c0601")
    peer_mac = bytes.fromhex("020000002303")
    guest_ip = socket.inet_aton("198.18.35.2")
    peer_ip = socket.inet_aton("198.18.35.3")
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", int(sys.argv[1])))
        listener.listen(1)
        listener.settimeout(30)
        print("LINK_MTU_PEER_READY", flush=True)
        connection, _ = listener.accept()
        with connection:
            deadline = time.monotonic() + 15
            arp_seen = False
            released = False
            while True:
                length = struct.unpack("!I", receive_exact(connection, 4, deadline))[0]
                if not 14 <= length <= 65536:
                    raise ValueError(f"invalid frame length {length}")
                frame = receive_exact(connection, length, deadline)
                if frame[12:14] == b"\x08\x06" and len(frame) >= 42:
                    arp = frame[14:42]
                    if arp[6:8] == b"\x00\x01" and arp[14:18] == guest_ip and arp[24:28] == peer_ip:
                        arp_seen = True
                elif frame[12:14] == b"\x88\xb5" and frame[14:25] == b"mtu-changed":
                    if not arp_seen:
                        raise ValueError("MTU marker arrived before the ARP request")
                    arp = struct.pack("!HHBBH", 1, 0x0800, 6, 4, 2) + peer_mac + peer_ip + guest_mac + guest_ip
                    send_frame(connection, guest_mac + peer_mac + b"\x08\x06" + arp)
                    released = True
                elif released and frame[12:14] == b"\x08\x00" and len(frame) >= 34:
                    ip = frame[14:]
                    header_len = (ip[0] & 15) * 4
                    packet_len = int.from_bytes(ip[2:4], "big")
                    if ip[9] != 17 or ip[12:16] != guest_ip or ip[16:20] != peer_ip:
                        continue
                    if packet_len != 1478:
                        raise ValueError(f"queued IP packet length differs from Linux: {packet_len}")
                    flags_offset = int.from_bytes(ip[6:8], "big")
                    if ip[0] >> 4 != 4 or header_len < 20 or header_len > packet_len or len(ip) < packet_len:
                        raise ValueError("queued IP packet has an invalid header or length")
                    if flags_offset & 0x3fff:
                        raise ValueError("queued datagram was fragmented after the MTU change")
                    payload = ip[header_len:packet_len]
                    if len(payload) != 1458 or payload[8:] != b"M" * 1450:
                        raise ValueError("queued UDP datagram is incomplete")
                    source, destination, udp_len, _ = struct.unpack("!HHHH", payload[:8])
                    if (source, destination, udp_len) != (43001, 43002, 1458):
                        raise ValueError("queued UDP header differs from the sent datagram")
                    udp = struct.pack("!HHHH", 43002, 43001, 14, 0) + b"mtu-ok"
                    ip_header = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(udp), 1, 0, 64, 17, 0, peer_ip, guest_ip)
                    ip_header = ip_header[:10] + struct.pack("!H", checksum(ip_header)) + ip_header[12:]
                    send_frame(connection, guest_mac + peer_mac + b"\x08\x00" + ip_header + udp)
                    print("LINK_MTU_PEER_PASS fragments=1", flush=True)
                    break


if __name__ == "__main__":
    main()
