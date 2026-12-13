import gzip, pathlib, struct, sys
src = pathlib.Path(sys.argv[1]).read_bytes()
assert src[:5] == b"\x7fELF\x02" and struct.unpack_from("<HH", src, 16) == (2, 62)
def pad(x):
    return x + b"\0" * (-len(x) % 4)
def entry(name, mode, data, ino):
    name = name.encode() + b"\0"
    fields = (ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name), 0)
    return pad(("070701" + "".join("%08x" % v for v in fields)).encode() + name) + pad(data)
trailer = entry("TRAILER!!!", 0, b"", 2)
positive = gzip.compress(entry("init", 0o100755, src, 1) + trailer, mtime=0)
negative = gzip.compress(trailer, mtime=0)
if len(sys.argv) == 4:
    pathlib.Path(sys.argv[2]).write_bytes(positive)
    pathlib.Path(sys.argv[3]).write_bytes(negative)
else:
    p, n = gzip.decompress(positive), gzip.decompress(negative)
    assert p[:6] == b"070701" and p[110:115] == b"init\0"
    assert int(p[54:62], 16) == len(src) and p[116:116+len(src)] == src
    assert p[116+len(src)+(-len(src)%4):] == n and n[110:121] == b"TRAILER!!!\0"
    print("ELF and positive/negative archive structure passed:",len(src),len(positive),len(negative))
