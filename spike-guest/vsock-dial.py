#!/usr/bin/env python3
"""Host side of the Asterinas spike vsock round trip.

Connects to the Firecracker vsock Unix socket, issues the host-initiated
"CONNECT <port>" command (see firecracker vmm vsock unix muxer), then sends a
payload and checks the guest echo. Exits 0 on an exact echo match.
"""
import socket
import sys


def main() -> int:
    uds, port, payload = sys.argv[1], int(sys.argv[2]), sys.argv[3].encode()
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(20)
    s.connect(uds)
    s.sendall(("CONNECT %d\n" % port).encode())
    data = b""
    while not data.endswith(b"\n"):
        chunk = s.recv(64)
        if not chunk:
            print("VSOCK-HOST handshake EOF, got=%r" % data)
            return 1
        data += chunk
    print("VSOCK-HOST handshake: %r" % data)
    if not data.startswith(b"OK "):
        print("VSOCK-HOST handshake failed")
        return 1
    s.sendall(payload)
    echo = b""
    while len(echo) < len(payload):
        chunk = s.recv(256)
        if not chunk:
            break
        echo += chunk
    print("VSOCK-HOST sent=%r received=%r match=%s" % (payload, echo, echo == payload))
    return 0 if echo == payload else 1


if __name__ == "__main__":
    sys.exit(main())
