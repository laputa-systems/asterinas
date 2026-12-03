#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

import socket
import struct
import sys
import time

import router_advert_peer as peer

source = socket.inet_pton(socket.AF_INET6, 'fe80::2')
guest = socket.inet_pton(socket.AF_INET6, 'fe80::5054:ff:fe6c:601')
peer_mac = bytes.fromhex('525600000002')
guest_mac = bytes.fromhex('5254006c0601')


def make_frame(destination_mac: bytes, destination: bytes, next_header: int, payload: bytes) -> bytes:
    header = struct.pack('!IHBB16s16s', 6 << 28, len(payload), next_header, 255, source, destination)
    return destination_mac + peer_mac + bytes.fromhex('86dd') + header + payload


def pseudo(destination: bytes, length: int, protocol: int) -> bytes:
    return source + destination + struct.pack('!I3xB', length, protocol)


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: ipv6_ethernet_peer.py PORT")
    with socket.socket() as server:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(('127.0.0.1', int(sys.argv[1])))
        server.listen(1)
        server.settimeout(30)
        print('IPV6_PEER_READY', flush=True)
        connection, _ = server.accept()
        with connection:
            deadline = time.monotonic() + 60
            while True:
                length = struct.unpack('!I', peer.read_exact(connection, 4, deadline))[0]
                if not 14 <= length <= 65536:
                    raise ValueError('invalid frame length')
                frame = peer.read_exact(connection, length, deadline)
                if len(frame) < 54 or frame[12:14] != b'\x86\xdd':
                    continue
                ip = frame[14:]
                length = int.from_bytes(ip[4:6], 'big')
                if ip[0] >> 4 != 6 or len(ip) < 40 + length:
                    raise ValueError('invalid IPv6 packet')
                payload = ip[40:40 + length]
                if ip[6] == 58 and len(payload) >= 24 and payload[0] == 135 and payload[8:24] == source:
                    if ip[7] != 255 or ip[8:24] != guest or payload[1] != 0:
                        raise ValueError('invalid NS source or hop limit')
                    pseudo_header = ip[8:40] + struct.pack('!I3xB', length, 58)
                    if peer.checksum(pseudo_header + payload):
                        raise ValueError('invalid NS checksum')
                    advert = struct.pack('!BBHI16s', 136, 0, 0, 0x60000000, source) + bytes.fromhex('0201') + peer_mac
                    advert = advert[:2] + struct.pack('!H', peer.checksum(pseudo(guest, len(advert), 58) + advert)) + advert[4:]
                    packet = make_frame(guest_mac, guest, 58, advert)
                    connection.sendall(struct.pack('!I', len(packet)) + packet)
                    print('IPV6_PEER_NEIGHBOR', flush=True)
                elif ip[6] == 17 and ip[8:24] == guest and ip[24:40] == source:
                    if frame[:6] != peer_mac or len(payload) < 8:
                        raise ValueError('invalid UDP destination')
                    source_port, destination_port, udp_length, checksum = struct.unpack('!HHHH', payload[:8])
                    if source_port != 38123 or destination_port != 38124 or udp_length != len(payload) or checksum == 0:
                        raise ValueError('invalid UDP header')
                    pseudo_header = ip[8:40] + struct.pack('!I3xB', udp_length, 17)
                    if peer.checksum(pseudo_header + payload):
                        raise ValueError('invalid UDP checksum')
                    response = struct.pack('!HHHH', destination_port, source_port, udp_length, 0) + payload[8:]
                    response = response[:6] + struct.pack('!H', peer.checksum(pseudo(guest, udp_length, 17) + response)) + response[8:]
                    packet = make_frame(guest_mac, guest, 17, response)
                    connection.sendall(struct.pack('!I', len(packet)) + packet)
                    print('IPV6_PEER_UDP_ECHO', flush=True)
                    return


if __name__ == '__main__':
    main()
