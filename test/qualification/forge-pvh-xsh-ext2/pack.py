import hashlib,pathlib,stat,sys
from qualcore.initramfs import CpioEntry,newc_archive,probe_entries
base=pathlib.Path(sys.argv[1]); x=pathlib.Path(sys.argv[2]).read_bytes()
if hashlib.sha256(x).hexdigest()!=sys.argv[3]: raise SystemExit("wrong pinned XSH")
entries=[e for e in probe_entries(x,b'') if not e.name.startswith('qual')]
entries.extend((CpioEntry('sys',stat.S_IFDIR|0o755),
                CpioEntry('persist',stat.S_IFDIR|0o755),
                CpioEntry('persist.xsh',stat.S_IFREG|0o444,(base/'persist.xsh').read_bytes()),
                CpioEntry('disk-helper',stat.S_IFREG|0o555,(base/'disk-helper').read_bytes())))
data=newc_archive(entries)
with pathlib.Path(sys.argv[4]).open('xb') as f: f.write(data)
print(hashlib.sha256(data).hexdigest())
