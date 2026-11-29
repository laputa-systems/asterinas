import os
import re

fd = os.open('/proc/1014/mem', os.O_RDONLY)
base = 0xfffd3fe00000
needle = re.compile(rb'/ext2/unix_datagram_bind/s([0-9]{1,4})\x00')
matches = set()
for offset in range(0, 1024 * 1024 * 1024, 16 * 1024 * 1024):
    data = os.pread(fd, 16 * 1024 * 1024, base + offset)
    matches.update(int(m.group(1)) for m in needle.finditer(data))
print(sorted(matches)[-20:])
