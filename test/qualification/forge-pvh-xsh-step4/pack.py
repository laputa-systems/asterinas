import hashlib, pathlib, stat, sys
from qualcore.initramfs import CpioEntry, newc_archive, probe_entries
x, parent, child, out = map(pathlib.Path,sys.argv[1:5])
raw=x.read_bytes()
def pin(raw,sha):
    if hashlib.sha256(raw).hexdigest()!=sha:
        raise SystemExit('input digest mismatch')
pin(raw,sys.argv[5])
p,c=parent.read_bytes(),child.read_bytes()
pin(p,'5e4af9a55d17133bde1ce5ca82357dc835f941afa43a6991b69483f4dbb57d1b')
pin(c,'26cf1652a54603151749125acbfe0d2792e5a64db106306f8bde0b93c30b025a')
entries=[e for e in probe_entries(raw,b'') if not e.name.startswith('qual')]
entries.extend((CpioEntry('tmp',stat.S_IFDIR|0o1777),
                CpioEntry('process-fs.xsh',stat.S_IFREG|0o644,p),
                CpioEntry('child.xsh',stat.S_IFREG|0o644,c)))
data=newc_archive(entries)
with out.open('xb') as f: f.write(data)
print(hashlib.sha256(data).hexdigest())
