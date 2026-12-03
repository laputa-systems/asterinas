#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0

import socket
import struct
import sys
import time

import router_advert_peer as peer


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit("usage: linklocal_dad_peer.py PORT")

    with socket.socket() as server:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(('127.0.0.1', int(sys.argv[1])))
        server.listen(1)
        server.settimeout(30)
        print('ROUTER_ADVERT_PEER_READY', flush=True)
        connection, _ = server.accept()
        with connection:
            deadline = time.monotonic() + 30
            while True:
                length = struct.unpack('!I', peer.read_exact(connection, 4, deadline))[0]
                if not 14 <= length <= 65536:
                    raise ValueError('invalid frame')
                frame = peer.read_exact(connection, length, deadline)
                if len(frame) < 78 or frame[12:14] != b'\x86\xdd':
                    continue
                ip = frame[14:]
                length = int.from_bytes(ip[4:6], 'big')
                if (ip[0] >> 4 != 6 or ip[6] != 58 or ip[7] != 255 or
                        ip[40] != 135 or ip[41] != 0 or length < 24 or
                        len(ip) < 40 + length or ip[8:24] != bytes(16)):
                    continue
                target = ip[48:64]
                if target[:2] != b'\xfe\x80':
                    continue
                solicited = bytes.fromhex('ff0200000000000000000001ff') + target[-3:]
                if ip[24:40] != solicited or frame[:6] != b'\x33\x33\xff' + target[-3:]:
                    raise ValueError('invalid DAD destination')
                options = ip[64:40 + length]
                while options:
                    if len(options) < 2 or options[1] == 0:
                        raise ValueError('invalid DAD option')
                    option_length = options[1] * 8
                    if option_length > len(options) or options[0] == 1:
                        raise ValueError('invalid DAD option')
                    options = options[option_length:]
                pseudo = ip[8:40] + struct.pack('!I3xB', length, 58)
                if peer.checksum(pseudo + ip[40:40 + length]):
                    raise ValueError('invalid NS checksum')
                destination = socket.inet_pton(socket.AF_INET6, 'ff02::1')
                advert = struct.pack('!BBHI16s', 136, 0, 0, 0x20000000, target)
                advert += bytes.fromhex('0201525600000002')
                pseudo = target + destination + struct.pack('!I3xB', len(advert), 58)
                advert = advert[:2] + struct.pack('!H', peer.checksum(pseudo + advert)) + advert[4:]
                header = struct.pack('!IHBB16s16s', 6 << 28, len(advert), 58, 255, target, destination)
                packet = bytes.fromhex('33330000000152560000000286dd') + header + advert
                connection.sendall(struct.pack('!I', len(packet)) + packet)
                print('ROUTER_ADVERT_PEER_DUPLICATE_LINKLOCAL', flush=True)
                break
            try:
                while True:
                    length = struct.unpack('!I', peer.read_exact(connection, 4, deadline))[0]
                    if not 14 <= length <= 65536:
                        raise ValueError('invalid frame')
                    peer.read_exact(connection, length, deadline)
            except (EOFError, TimeoutError):
                pass


if __name__ == "__main__":
    main()
